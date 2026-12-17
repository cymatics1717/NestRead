**简体中文** | [English](TECH_DESIGN.en.md)

# NestRead — Rust 实现技术设计（Rust + Slint）

版本：0.3.0
适用代码：`rust/Cargo.toml`、`crates/nestread-core/`、`crates/nestread-app/`
行为规格：见根目录 [`TECH_DESIGN.md`](../TECH_DESIGN.md)；Qt 原实现见 [`../qt/TECH_DESIGN.md`](../qt/TECH_DESIGN.md)

## 目录

- [1. 背景与目标](#1-背景与目标)
- [2. 总体架构](#2-总体架构)
- [3. 核心数据模型](#3-核心数据模型)
- [4. 打开书籍与懒解压](#4-打开书籍与懒解压)
- [5. 文本编码](#5-文本编码)
- [6. 章节加载与链接解析](#6-章节加载与链接解析)
- [7. 分页排版与页面渲染](#7-分页排版与页面渲染)
- [8. 本地 HTTP 预览](#8-本地-http-预览)
- [9. Slint 界面与交互](#9-slint-界面与交互)
- [10. 线程、代次与生命周期](#10-线程代次与生命周期)
- [11. 设置与持久化](#11-设置与持久化)
- [12. 构建与平台](#12-构建与平台)
- [13. 错误处理](#13-错误处理)
- [14. 性能与内存预算](#14-性能与内存预算)
- [15. 已知限制与后续演进](#15-已知限制与后续演进)
- [16. 验证记录](#16-验证记录)
- 附录：对 Slint 的接口

## 1. 背景与目标

本实现是 Qt 版（见 `../qt/`）的 Rust 平行重写，行为规格与根目录共享设计一致（目录/分页语义、预览协议、设置键、链接解析候选顺序、验收基线）。

选型决策：

| 议题 | 选择 | 被排除的替代 | 理由 |
|---|---|---|---|
| UI 框架 | Slint | egui（即时模式交互弱）、Tauri（WebView 与“无浏览器内核”初衷相悖且无 Wasm 目标）、iced | 声明式 UI 最接近 QML；原生覆盖桌面/Android/iOS/Wasm |
| 正文渲染 | 自研光栅页面：cosmic-text 塑形 + 逐像素混合 | Slint `Text`（仅子集标签、无表格/行内图布局）、WebView | 测量与绘制共用同一引擎，页高天然贴合；表格/图片/链接矩形可控 |
| 分页测量 | 行级贪心装页（对齐旧版单元切片的语义） | 复刻 `QTextDocument` 单元测高+修复循环 | 行级装页由构造保证不超页高，无需修复循环 |
| 书籍存储 | 条目索引 + 懒解压 + LRU（同旧版） | 落盘解压/整本常驻 | 无落盘权限风险；来源抽象为 `Path \| Bytes` 统一三端 |
| HTTP 预览 | tiny_http 线程 + 核心纯函数 | axum（重）/自写 socket | 端点逻辑与旧版逐字对齐，传输层可替换 |

非目标与旧版一致：不实现完整 HTML5/CSS 布局引擎、JS、PDF/MOBI/AZW3；不做真 3D 翻叶（见第 9 节近似说明）。

## 2. 总体架构

```text
┌──────────────────────────────────────────────────────────────┐
│ Slint UI（AppWindow，ui/app.slint）                            │
│ 页眉/页脚、页面图层（正文/翻叶层）、目录/书库抽屉、对话框    │
│ 输入：TouchArea(press/release/move)、滚轮、FocusScope 键盘   │
└──────────────────────────────┬───────────────────────────────┘
                               │ properties / callbacks
┌──────────────────────────────▼───────────────────────────────┐
│ Reader 状态机（app.rs，UI 线程）                               │
│ open_book / load_link / next·prev_page / flip / settings     │
│ 三类代次 + per-job busy；worker 结果经 mpsc 通道由 30ms 定时器排空 │
└──────┬───────────────────┬───────────────────┬───────────────┘
       │ 解析（线程）       │ 分页（线程）        │ 扫描（线程）
┌──────▼──────┐   ┌────────▼────────┐   ┌──────▼──────┐
│ parse_book  │   │ paginate_chapter │   │ scan_folder │
└──────┬──────┘   └────────┬────────┘   └─────────────┘
       │                   │
┌──────▼───────────────────▼───────────────────────────────────┐
│ nestread-core（无 UI 依赖）                                    │
│ BookStore（zip 索引 + 双 LRU）· book/decode/library/preview   │
│ layout（DOM→块→分页）· text（cosmic-text 引擎）· render（光栅）│
└──────┬───────────────────────────────────────────────────────┘
       │ Arc<BookStore> + Arc<PreviewSnapshot>（Mutex 共享格）
┌──────▼───────────────────────────────────────────────────────┐
│ tiny_http 预览线程（http.rs）：serve_path 纯函数 + 动作回传通道 │
└──────────────────────────────────────────────────────────────┘

正文像素：layout 产出 DrawItem 列表 → render_page 光栅化为 RGBA
  → slint::Image（SharedPixelBuffer）→ Slint Image 元件显示
```

| 文件 | 职责 |
|---|---|
| `crates/nestread-core/src/store.rs` | ZIP 索引、懒解压、字节/图片双 LRU（各 64MiB） |
| `crates/nestread-core/src/book.rs` | container/OPF/NCX/nav 解析、链接候选解析 |
| `crates/nestread-core/src/decode.rs` | 声明编码嗅探 + `encoding_rs` 解码 |
| `crates/nestread-core/src/layout.rs` | DOM→块模型、CSS 子集、分页（行级装页） |
| `crates/nestread-core/src/text.rs` | cosmic-text 引擎：段落塑形、单行绘制 |
| `crates/nestread-core/src/render.rs` | 页面光栅化（矩形/图片/文本/链接下划线） |
| `crates/nestread-core/src/preview.rs` | 预览端点逻辑、侧边栏/书库面板生成、HTML 注入 |
| `crates/nestread-core/src/library.rs` | 书库递归扫描（深度/排序规则与旧版一致） |
| `crates/nestread-core/src/settings.rs` | JSON 设置模型与上限规则 |
| `crates/nestread-app/src/app.rs` | Slint 接线、状态机、手势/键盘/翻页、定时器排空 |
| `crates/nestread-app/src/http.rs` | tiny_http 服务器线程（共享快照格） |
| `crates/nestread-app/src/platform.rs` | 设置路径、选择器、外部打开、Wasm 文件读取 |
| `crates/nestread-app/ui/app.slint` | 界面声明（窗口/抽屉/对话框/手势区） |

## 3. 核心数据模型

与共享设计第 3 节一致，要点：`ParsedBook{title, version, toc_rel_dir, spines, html_paths, toc, renditions, rendition_index}`；`BookSource::Path(PathBuf) | Bytes(Arc<Vec<u8>>)` 统一桌面路径、Wasm Blob 字节与 Android 内容流——Qt 版三套来源分支在此收敛为一个枚举。

分页产物（`layout::SliceResult`）：`pages: Vec<PageLayout>`（每页 `items: Vec<DrawItem>` + `links: Vec<LinkRect>` + 页逻辑尺寸）与 `anchors: HashMap<fragment, page_idx>`（0 起、首次放置胜出）。`DrawItem` 三种：`TextLine`（片段文本+样式+盒宽+对齐，渲染时按同引擎重塑行）、`Image`（来源为条目或内存字节 + 目标尺寸）、`Rect`（表格边框/底纹/分隔线）。链接矩形为逻辑坐标（页内像素），供 UI 点击命中与悬停提示。

## 4. 打开书籍与懒解压

流程与共享设计第 4/5 节一致，实现要点：

- `BookStore::open_path/open_bytes`：只读中央目录建索引（跳过符号链接；重复规范化键后者胜出；目录占位条目入索引但读出为空）。zip 读取经 `Mutex<ZipArchive>` 串行化（`Read+Seek` 双实现：`File` 与基于 `Arc<Vec<u8>>` 的 `MemReader`）。
- `read_entry`：字节 LRU 命中直返；未命中按索引解压；单条 >64MiB 只返不缓存。`image_entry`：解码图 LRU 按 `w*h*4` 计量，超预算图片在逐出后仍入缓存（与旧版一致）。两路独立预算，非全局统一池。
- `parse_book`：container 去重保序；逐 rootfile 轻量取标题并对重复标题追加 ` (OPF茎)`；选中 OPF 全量解析（metadata 首个非空 `dc:title`、manifest 重复 id 后者胜出、spine 保留 `linear="no"`）；EPUB3 nav 选取顺序为 `epub:type` 含 `toc` 者 > 有直接 `ol` 子元素者 > 首个 `nav`；nav 为空回退 NCX 并覆盖 `tocRelDir`；书名回退：路径来源用 `completeBaseName`（首个 `.` 前），字节来源用文件名去扩展名。NCX 取首个 `navMap` 递归 `navPoint`；nav 条目：标题取首个非空者、链接由每个非空路径 a/link 覆盖（纯片段链接丢失）、子 `ol` 后者胜出，均只看直接子元素。
- ZIP 仅 store/deflate（`zip` crate `deflate` 特性）：bzip2/zstd 方法条目读取失败（与旧 `QZipReader` 同限，且去掉 C 依赖使 Wasm/Android 交叉构建可行）。

## 5. 文本编码

`decode_chapter_text`：BOM（encoding_rs `for_bom`）> XML 声明 > `<meta charset>` > `<meta content>`（仅前 1024 字节）> UTF-8 合法直通 > 非法时 ASCII 占比 >50% 用 windows-1252 否则 GB18030。收益：相对 Qt 版新增 Shift-JIS/EUC-JP/EUC-KR；代价：未映射字节容错为 WHATWG resync，与旧生成映射表在坏字节上可能不同。

## 6. 章节加载与链接解析

核心 `resolve_chapter_link` 与共享设计第 7 节的候选顺序逐项实现（scheme 链接取 path 丢 fragment、相对链接依次书根→`tocRelDir`→当前章节目录、纯片段返回 `ReloadCurrent`）。应用层 `activate_link`：http/https/mailto/tel 外部打开（不设置 pending 锚点——有意修正旧 QML 的陈旧锚点怪癖）；同章片段先查锚点表就地翻页（带方向翻叶）；其余走 `load_link`（设置 pending 锚点后按候选解析加载）。无匹配静默无操作，pending 锚点保留待下次分页消费（与旧版一致）。

## 7. 分页排版与页面渲染

### 7.1 DOM→块模型（`layout::Builder`）

scraper（html5ever）解析章节；容器标签（div/section/aside/figure…）递归展平，块标签（p/h1-h6/blockquote/li/dt/dd/pre/figcaption）成段，表格单独成块，列表项带前缀（`• `/`N. `）与缩进，白名单跳过 script/style/svg/math 等。行内样式：b/strong、i/em、code（等宽）、sub/sup/small/rt 缩放、a 链接（颜色默认主题蓝+下划线在渲染层）、font 的 color/size/face。空白按 HTML 规则折叠（nbsp 保留），`<pre>` 保留原样。图片在段落中切断为独立 Image 块（行内小图标不支持同行排版），支持相对路径与 `data:` URI，远程 http 图跳过。

CSS 子集：解析内嵌 `<style>` 与链接样式表（相对章节目录经 store 读取）；选择器支持标签/类/id/复合/后代组合；应用属性：font-weight/style/size、color、text-align、text-decoration、vertical-align（仅缩放）、font-family（mono 识别）、display:none、margin-top/bottom/left、line-height。优先级：标签 < 类/id < 行内 style（同级按声明序）。块默认边距/字号：p 段后 0.55em，h1 1.9em、h2 1.6em…，blockquote 左缩进 1.2em，li 段后 0.25em；行高 1.35×字号（CSS line-height 可覆盖）。

### 7.2 塑形（`text::TextEngine`）

全应用共享一个 `Arc<Mutex<TextEngine>>`（FontSystem + SwashCache）。`shape_paragraph` 以样式 spans 调 `Buffer::set_rich_text`，按字号缩放逐 span 设置 `CacheMetrics`，产物为视觉行：每行含片段（文本/样式/相对 x/宽度）、行顶、行高与段落字节范围。空段落回一行空白行高。

字体匹配的防护：cosmic-text 的 `Attrs::matches` 只按 style/stretch 过滤（不看 family），一旦匹配列表为空，塑形处以 `expect("no default font found")` panic。因此（1）通用族（sans/mono/serif）在启动时解析为字体库中实际存在的族，绝不指向未加载的字体；（2）Android 额外加载 `/system/fonts` 下的等宽与斜体文件；（3）字体库没有任何斜体 face 时，斜体请求降级为常规样式（宁可不倾斜也不 panic）。即便如此，解析/分页工作线程仍用 `catch_unwind` 包裹：panic 转为 `SliceFailed` 事件，由 UI 清理 busy 并提示错误，绝不把忙碌遮罩永久留下；UI 侧取引擎锁时忽略 mutex 中毒。

### 7.3 行级装页（`layout::Pager`）

段落逐行放置：页内剩余高度不足以放下一行则换页（单行超页高时整行放置并接受裁剪，与旧版极端单元策略一致）；页首丢弃段前边距，段后边距计入游标。图片：按 `min(页宽/自然宽, 页高/自然高, 1)` 缩放、水平居中，放不下换页。分隔线占 1em。表格：列等宽（colspan 合并列宽），单元格递归流式布局（无页高限制），行高取最大单元格高，整行放不下换页（单行超页高整行放置，与旧版接受的限制一致），表头底纹+边框绘制。锚点随行放置记录页码；链接片段随行生成矩形（逻辑坐标）。

### 7.4 页面渲染（`render::render_page`）

逻辑页按 `scale`（窗口 scale-factor，钳制 0.5–4）光栅为 RGBA：背景填充→按序画矩形/图片（Triangle 缩放+alpha 混合）/文本行（`draw_line` 按存储的盒宽与对齐用同一引擎重塑，逐像素覆盖率混合；链接未显式着色时用主题链接色）→链接下划线（边框基线近似 `y+0.82h`）。当前页渲染结果按页号缓存（键含 scale 与明暗），翻页前页、主题/缩放变化时失效重渲。

### 7.5 已知边界

下划线仅链接绘制（`<u>` 等不绘）、`<ruby>` 的 rt 仅缩小不注音排版、SVG/MathML 内容跳过（旧版同样不支持）、两端对齐在重塑行时近似、段首缩进（text-indent）未实现、超高表格单行可溢出一屏。

## 8. 本地 HTTP 预览

实现为核心纯函数 + 传输线程：`preview::serve_path(store, snapshot, path, query)` 返回状态/MIME/体/动作；`http.rs` 用 tiny_http 在 127.0.0.1 临时端口起线程，请求时克隆共享格中的 `Arc<BookStore>` 与 `Arc<PreviewSnapshot>`（切书时整格替换，含 `applied_books`、侧边栏与书库面板的已缓存 HTML），动作经通道回传状态机。端点、注入样式、轮询脚本、字体面板脚本、侧边栏“仅标题页跳过”（正文 ≤80 字且无 `<img`，扫描前 64KiB）与书库面板生成逻辑均与旧实现字节对齐；全部响应带 `no-store`/`no-cache`。Wasm 目标不启动服务器（`cfg(target_arch="wasm32")`），状态栏不显示地址。

## 9. Slint 界面与交互

Linux 桌面启用客户端装饰（`no-frame` + `WindowMoveArea` 拖动 + 自绘最小化/最大化/关闭按钮）：GNOME/Mutter 的服务端标题栏字体对中文字形回退缺失，书名进系统标题栏会显示为方框，而应用内页眉的字体栈渲染正常——CSD 后不存在系统标题栏，中文标题只出现在页眉；OS 窗口标题（任务栏/概览用）在 Linux 上仍做消毒（非 ASCII 安全范围回退为 “NestRead”），其他平台保留完整书名。

界面语言仿 Foliate（`../docs/PROCESS.md` 记录了本轮改版）：

- **配色**：浅色纸面 `#f7f3ec` / 文字 `#2a2622` / 栏 `#efe9df` / 表面 `#fbf8f3` / 强调 `#2f6b9a`；深色 `#16181b` / `#e6e2da` / `#1e2126` / `#24262b` / `#8ab4f8`。`nestread-core` 的 `PageColors` 同步更新，页面光栅底色与 Slint 窗口一致（避免页面与页边两种底色）。
- **正文尺寸**：最大行宽 920px 居中，页边距紧凑 14 / 桌面 40；实际测量宽 = min(窗口宽 − 2·页边距, 920)，超宽窗口得到书本式行长。页眉 44dp（移动端 44+安全区）、页脚 44dp（移动端 46+安全区）。
- **可隐藏外壳**：中央带（纵向 30%–70%）点按在所有平台切换页眉/页脚；桌面端由 30ms 轮询定时器检查 `last_chrome_activity`，空闲 5 秒自动隐藏，鼠标在正文移动、滚轮/点按或指针进入保留带即恢复。两条栏始终保留布局高度（隐藏时背景改为页面色、内容不实例化），所以显隐不改变视口、不触发重分页（移动端旧行为是隐藏后重新分页）。
- **页眉与菜单**：左侧「目录」，中间书名（加粗、省略），右侧忙碌指示槽、夜间/日间与「菜单」；菜单（`PopupWindow`）含书库、浏览器预览、全屏（桌面）、选择版本（多 rendition）、A−/A+ 与关于。Linux 桌面在菜单右侧另有最小化/最大化/关闭按钮。
- **页脚**：Foliate 式导航条，仅 `‹`、可拖动的整书进度滑块与 `›`；滑块上方显示章节/页码（`readingProgress = (章索引 + 章内页比例) / 章数`），拖动中每 150ms 节流追逐手指（`scrub-to`）：同章内直接翻叶到对应页，跨章则加载新章并在到达时滑入（位移 + 透明度 130ms 动画），拖动期间不显示忙碌遮罩；释放后经 `seek-to` 落到最终位置（同章同样翻叶）。原页脚里的目录/书库/字号/时钟与独立状态条均已移走。
- **抽屉与弹窗**：目录行最多 3 行换行（超出省略，行高随内容增长），书库文件名单行；目录/书库为扁平圆角行（悬停以强调色 10% 淡染、展开行 6%，无斑马纹与行边框），标题 18px 加粗 + 分隔线；弹窗统一表面色、1px 分隔线、10px 圆角。
- **布局常量**：紧凑阈值宽 ≤640px（`compact` 为 out 属性供 Rust 读取）、抽屉宽紧凑 `min(85%宽,420)` / 桌面 `min(38%,520)`、树行高紧凑 44 / 桌面 36（或字号 1.5 倍取大）。

窗口初始 1280×800、最小尺寸由 Rust 侧窗口属性约束（Slint 声明宽高与 min-* 不能同设，故只在 Slint 设初始尺寸）。

输入：

- 点击/滑动（同一 TouchArea 的 press/release）：水平位移 ≥ max(48, 12%页宽）且横向占优 → 滑动翻页（竖滑不翻）；小位移为点按——先命中链接（逻辑坐标查链接矩形），再按左右 28% 翻页区（纵向 8%–92%），中央带（30%–70%，所有平台）切换工具栏显隐；
- 滚轮（TouchArea 的 `scroll-event`，窗口级回调在 Slint 1.19 不存在）：180ms 节流，方向同旧版；
- 键盘（FocusScope `capture-key-pressed`，forward-focus 到窗口）：←↑PgUp/→↓PgDn/Space 翻页、Home/End、F 全屏、C/B 抽屉、O 打开、+/- 字号、Q 退出、Esc/Backspace 分层关闭（错误>关于>版本>目录>书库>翻页动画>紧凑工具栏>未处理）。特殊键以 Slint 私用码传入（ESC `\u{1b}`、方向键 `\u{F700}` 起、Home/End/PgUp/PgDn `\u{F729}`/`\u{F72B}`/`\u{F72C}`/`\u{F72D}`）；
- 悬停（桌面非紧凑）：移动时命中链接显示指针光标与 220px 提示框（3000ms 语义简化为移出即隐）；
- 翻页动画近似：目标页立即成为底图（与旧版“动画开始即切页”一致），旧页图像以铰链侧收缩（前半程 cos 收缩、后半程不可见）+ 0.28·sin 阴影模拟翻叶，300ms；动画可打断——新的翻页请求立即结束当前动画并继续下一页（快速连点不丢输入），重分页/锚点跳转/ Esc 也立即终止；
- 抽屉/对话框：目录与书库为左右滑出面板（目录每次打开展开至深度 2，书库不自动展开；父行点按=展开+选中、指示区点按=仅展开；遮罩点击关闭），错误/版本/关于为居中模态层（尺寸规则继承旧版：关于按窗口宽高百分比并钳制）；忙碌遮罩阻塞输入。About 内容由 pulldown-cmark 以 GFM 选项解析后转换为 StyledText 子集（标题转粗体段落、表格转分隔行、任务列表保留 `[ ]`/`[x]`、删除线/链接/行内代码原生支持、图片与脚注降级为纯文本），解析失败才回退纯文本；链接点击经 `about-link` 回调走系统浏览器。

## 10. 线程、代次与生命周期

三类代次计数（book/slice/folder）+ 三路在飞标记派生的 `busy`（解析/切片/扫描各一，完成时仅清除自身标记；旧版单一布尔在“开书后变更书库目录”时会残留遮罩假死，两实现均已修复）：解析/分页/扫描各 spawn 线程（Wasm 同步内联执行后经同一通道回投），结果经 `mpsc` 由 30ms Slint 定时器在 UI 线程排空；代次不符的结果直接丢弃且不触碰 busy 标记。视口指标（宽=容器宽−2·页边距、高=容器高、字号）由定时器轮询 Slint 的 `content-w/h` out 属性合成（Slint `changed` 处理器对初始布局不触发、单靠回调会永不指标的教训），Rust 侧 250ms 防抖后比对（变化才重分页）；字号变化由 UI 命令把当前尺寸以新字号重报。原生文件/文件夹选择在独立工作线程同步运行（结果经同一通道回传），避免在 UI 线程嵌套阻塞对话框导致界面冻结。分页位置恢复优先级（`finish_slicing`）：pending 锚点 > 跳转末页 > 同章比例映射 > 首页，与旧版 `pagesReady` 一致。预览服务器线程独立持有共享格，动作回传走同一通道枚举。

原生文件/文件夹选择器在独立工作线程同步运行（结果经同一通道回传）：在 UI 线程同步调用阻塞式 GTK/portal 对话框会与外层事件循环争抢分发、呈现为界面冻结（Wayland 下尤甚），故 `open-file/folder` 只负责派发线程并置位防重入标记，结果到达后再打开书/扫描。

## 11. 设置与持久化

JSON 文件（桌面等平台为 `dirs::config_dir()/nestread/settings.json`，无配置目录时回退 `.config/nestread/settings.json`；Android 为应用私有目录 `files/settings.json`），字段与语义见共享设计第 10 节；`positions`/`pages`/`renditionChoices` 超 100 本时删最旧一项（BTreeMap 序近似旧版 `keys[0]`）。写入时机：`remember_position` 同时记录章节与页码并更新 `lastBook`，翻页/分页完成时节流（1 s）写盘、切换章节立即写；字号/深色即时写；文件夹选择写 `lastFolder`。恢复在分页完成后应用，页码按实际页数钳制。文件不存在时字号默认取平台值（桌面 20、移动 17）。

## 12. 构建与平台

| 平台 | 状态 | 备注 |
|---|---|---|
| Linux/macOS/Windows 桌面 | ✅ 构建并实测运行 | winit + femtovg；系统字体经 fontdb（CJK 回退同理） |
| Android arm64 | ✅ 真机验证（PHK110 / Android 16） | 清单在 `rust/android/`（活动为 `BookPickerActivity`，继承 NativeActivity 并承接选择器结果）；VIEW 冷启动经 JNI + ContentResolver 读入内存字节打开（`read_view_intent_book`，`android_main` 在窗口创建前执行意图读取并存活动全局引用）；「打开文件…」返回带持久化读授权的 SAF URI，经拷贝缓存后按路径打开（`pick_file_android`）；「选择文件夹…」经 `ACTION_OPEN_DOCUMENT_TREE` 后以 DocumentsContract 树扫描填充书库，点书经拷贝缓存（`files/books/`，保留最近 3 本）打开；安全区走后端真实 insets；JDK17+javac 供 Slint Android 构建脚本；`.so` 另含 `std::__ndk1::__hash_memory` 兼容垫片（NDK 27/29 的 libc++_shared 已不再导出该符号，见 `lib.rs`）；选择器在工作线程运行并轮询静态结果字段 |
| WebAssembly | ⚠️ 构建、wasm-bindgen 打包、启动路径已验证 | 无 TCP 预览（自动禁用）、整本读入内存、主线程同步分页、内嵌 Droid 字体；无头环境跑不通 winit-web 事件循环（最小示例同现），真实浏览器交互待复核 |
| iOS | ❌ 未验证 | 仅结构就绪（`with_platform_fonts` 内嵌字体分支） |

构建命令见 `rust/README.md` 与根目录统一入口（根 `CMakeLists.txt` 的 `nestread_rust` 自定义目标、`make rust`）。

## 13. 错误处理

| 情形 | 行为 |
|---|---|
| 源文件不存在 | 弹窗错误，不启动解析、不触碰 busy/代次 |
| ZIP 不可读/缺 container、rootfile、OPF | 工作线程返回具体错误，GUI 弹窗；旧书状态不变 |
| 书脊为空 | 拒绝打开并报错 |
| 章节条目不存在 | 弹窗错误，不发出该页结果 |
| 图片缺失/不可解码 | 跳过该图（不报错） |
| HTTP 路径不在索引 | 404 |
| 快速换书/改窗口 | 代次过期结果丢弃 |

## 14. 性能与内存预算

开书只读中央目录与少量元数据，成本与条目数相关；章节只解压当前章与用到的图片；分页后只渲染一屏。缓存：字节 64MiB + 解码图 64MiB（预算见第 4 节）；渲染按页缓存物理图（当前页+翻页层），scale/主题变化整表失效。实测（集成测试）：600×800/20px 下 40 段中文章节逐页底边均 ≤801px，2x 渲染非背景像素正常。首屏瓶颈为 FontSystem 系统字体加载（约百毫秒级，进程内单例）。

## 15. 已知限制与后续演进

1. 翻页为近似动画；真 3D 翻叶需 Slint 旋转/透视支持或自定义渲染层。
2. Android：SAF 选择器与树扫描已通；后续可把单文件打开的整本读入改为流式拷贝缓存（现经拷贝缓存落盘后按路径懒解压，拷贝本身仍是整本读入内存再写出）、多 ABI 与签名发布流程；VIEW 运行中二次打开（`singleTask` 下 onNewIntent 不转发）亦待处理。
3. Wasm：真实浏览器交互回归（文件选择、翻页、字体）；文件夹选择受平台限制维持单文件。
4. 桌面拖放打开未接线（winit drop 事件）；正文不可选字（光栅页固有限制，与旧版 Text 已无选字一致）。
5. 排版推进：text-indent、`<u>` 下划线、行内图片同行排版、两端对齐精确重塑、SVG 栅格化（resvg）、更全的 CSS 选择器与继承。
6. 统一内存预算池替代多级缓存；相邻章节页表预取（不预解压整书）。
7. HTTP 预览如需局域网暴露须加会话令牌并重估监听面（默认维持回环）。

## 16. 验证记录

本轮（Rust 重写落地时）：

- 单元与集成测试：`cargo test` 13 单元 + 5 集成全绿——集成覆盖 EPUB3 nav 嵌套目录与锚点链接、EPUB2 NCX、双 rendition 标题消歧与预览端点（根别名内容、版本计数、版本切换动作、404）、40 段章节逐页贴合与脚注锚点、CJK 塑形宽度、书库扫描深度/排序/空目录剪枝、面板 HTML 生成；
- 桌面运行时：debug/release 均以合成书实际启动开书并经 HTTP 预览读取当前章（注入侧边栏/工具栏、`<base>`、版本端点递增正确）；启动时曾修复书库扫描对多字节文件名的字节切片 panic（已补回归：扫描含中文名文件不崩溃）；
- Android：`aarch64-linux-android` check 与 cdylib 链接通过，`nm -D` 确认导出 `android_main`；手工打包 APK（aapt2 link + d8 Slint 后端 Java 类 + zipalign + apksigner 调试签名）安装到 PHK110（Android 16、1240×2772）真机验证：冷启动主界面、VIEW 意图打开测试书（JNI 读字节路径）、点按翻页、目录/书库抽屉（遮罩点击关闭）、夜间模式切换均正常；期间修复真机暴露的问题——`.so` 缺失 `__hash_memory` 符号无法 dlopen（已加兼容垫片）、窗口宽度声明覆盖后端逻辑尺寸致布局裁剪（已去掉 .slint 宽度声明，桌面初始尺寸改由 Rust 设置）、Android 无 CJK/拉丁字体回退致豆腐块（显式加载 `/system/fonts` 字体文件 + 自定义 Fallback 链 + Slint 编译期导入内嵌字体）；
- Wasm：`cargo build --target wasm32-unknown-unknown --lib` + `wasm-bindgen --target web` 打包成功；启动期 panic（`SystemTime::now` 未实现、`visible` 未设）已修复并经检查点日志确认到达 run loop；无头 Chrome/Firefox 均无法运行 winit-web 事件循环（10 行最小示例同样无画布），故浏览器内画面/交互未在此环境验证；
- 行为验收基线（语料、判定标准）与共享设计第 11 节一致，Qt 版实测记录见 `../qt/TECH_DESIGN.md` 第 16 节。

## 附录：对 Slint 的接口

属性（Rust → UI）：`dark`、`bookTitle`、`serverUrl`、`busy`、`centerLabel`（含章节/页码）、`readingProgress`（整书进度 0–1）、`isMobile`、`safeTop/safeBottom`、`tocFontSize`、`tocRows/libraryRows`（扁平化行：标题/路径/深度/是否有子/已展开）、`libraryCount`、`renditionTitles`、`currentRendition`、`chromeVisible`、`showToc/showLibrary/showRenditionDialog/showErrorDialog/showAboutDialog`、`errorText`、`aboutText`、`pageImage/flipFrontImage/flipping/flipForward/flipFrontWidth/flipShadeOpacity`、`linkHovered/linkTooltip/linkTipX/linkTipY`、`compact`（out，供 Rust 计算标签与手势）。

回调（UI → Rust）：`metrics-changed(w,h)`、`page-press/release/move(x,y)`、`wheel-turn(next)`、`key-event(text)->bool`、`prev-page/next-page`、`seek-to(p)`、`chrome-activity()`、`font-inc/dec`、`toggle-dark/fullscreen`、`toggle-toc/library`、`open-about/renditions`、`rendition-chosen(i)`、`open-file/folder`、`server-clicked`、`toc-toggle(i)/toc-activate(link)`、`library-toggle(i)/library-activate(path)`。
