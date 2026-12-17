**简体中文** | [English](TECH_DESIGN.en.md)

# NestRead — EPUB 阅读器共享技术设计

版本：0.3.0（双实现：`qt/` C++/Qt 与 `rust/` Rust+Slint）
适用范围：两套实现共用的行为规格、数据模型与验收基线；各实现细节见子项目文档。

## 目录

- [1. 背景与目标](#1-背景与目标)
- [2. 仓库结构与构建矩阵](#2-仓库结构与构建矩阵)
- [3. 核心数据模型](#3-核心数据模型)
- [4. 打开书籍流程](#4-打开书籍流程)
- [5. 懒加载虚拟层](#5-懒加载虚拟层)
- [6. 文本编码](#6-文本编码)
- [7. 章节加载与链接解析](#7-章节加载与链接解析)
- [8. 超长章节分页（行为要求）](#8-超长章节分页行为要求)
- [9. 本地 HTTP 预览（行为规格）](#9-本地-http-预览行为规格)
- [10. 设置与持久化（行为规格）](#10-设置与持久化行为规格)
- [11. 验收基线（两实现共用）](#11-验收基线两实现共用）
- 附录：子项目文档地图

## 1. 背景与目标

NestRead 是轻量 EPUB 阅读器，同一套界面与行为面向桌面与移动端，两个实现（`qt/` 与 `rust/`）共用本文件定义的行为规格：

目标：

- 支持 EPUB 2.0 与 EPUB 3.0 正文、目录和书内链接；
- 不引入浏览器内核，正文由各自的富文本/排版引擎渲染；
- 避免把整章生成一张巨型 GPU 纹理，超长章节稳定分页，只渲染当前一屏；
- ZIP 条目不落盘解压，首次打开和移动端运行不依赖可写缓存目录；
- 解析、分页测量和书库扫描不在 UI 线程执行（Wasm 版例外，主线程同步）；
- 桌面保留键盘、滚轮和拖放（Qt 版）/键盘与滚轮（Rust 版），窄屏提供触控翻页与足够大的触控目标；
- 自带仅本机可达的 HTTP 预览服务，两实现输出同一套端点与注入 UI。

非目标：不实现完整 HTML5/CSS 布局引擎、JavaScript 或固定版式 EPUB 的交互执行环境；不解析 PDF/MOBI/AZW3。

关键共识决策（两实现一致）：

| 议题 | 选择 | 理由 |
|---|---|---|
| 书籍存储 | 条目索引 + 按需解压 + LRU | 无落盘权限与闪存写入；整本常驻有移动端内存上限风险 |
| 长章节分页 | 引擎实测切片/QML 或光栅只渲染一屏 | 超过 GPU 纹理上限会空白且耗显存 |
| 图片供给 | 内存字节/解码缓存双通道 | 两类文档的图片加载路径本就不同，完全留在内存 |
| 浏览器预览 | 服务端注入轻量 UI（侧边栏/工具栏/轮询） | 单二进制、零构建前端；轮询成本可控 |

## 2. 仓库结构与构建矩阵

```text
.
├── qt/                    # C++/Qt 6 实现（独立 CMake 子项目）
│   ├── CMakeLists.txt  main.cpp  epubreader.{hpp,cpp}  qml/
│   ├── android/        res.qrc   fonts/
│   ├── README.md       TECH_DESIGN.md（Qt 实现细节）
├── rust/                  # Rust + Slint 实现（独立 Cargo 工作区）
│   ├── Cargo.toml      crates/nestread-core/  crates/nestread-app/
│   ├── web/            android/（清单与图标）  fonts/
│   ├── README.md       TECH_DESIGN.md（Rust 实现细节）
├── CMakeLists.txt         # 统一构建入口（根）：Qt 子目录 + Rust Cargo 自定义目标
├── Makefile               # 统一/独立构建的快捷入口
├── docs/                  # 共享截图等素材
├── README.md              # 仓库总览（双实现构建矩阵）
└── CHANGES.md             # 双实现共享变更日志
```

> 字体素材：Droid Sans Fallback 已分别复制到 `qt/fonts/` 与 `rust/fonts/`，使每个子项目脱离仓库根目录也能独立编译；根目录不再保留 `fonts/`。

| 构建方式 | 命令 | 说明 |
|---|---|---|
| Qt 独立 | `cmake -S qt -B build/qt -DCMAKE_PREFIX_PATH=<Qt> && cmake --build build/qt` | 只需 Qt 6.5+（含 `CorePrivate`、`Quick`、`Xml`、`Network`、`HttpServer`、`Concurrent`） |
| Rust 独立 | `cargo build --manifest-path rust/Cargo.toml` | 只需 Rust 与系统图形库；工作区根在 `rust/`，产物在 `rust/target/` |
| 统一（CMake，根） | `cmake -S . -B build -DNESTREAD_BUILD_QT=ON -DNESTREAD_BUILD_RUST=ON && cmake --build build` | 两侧同树构建；`-DNESTREAD_BUILD_QT=OFF` 时无需 Qt，`-DNESTREAD_BUILD_RUST=OFF` 时无需 cargo |
| 统一（Make） | `make all`（默认 Qt 前缀 `~/Qt/6.12.1/gcc_64`，`QT_PREFIX=` 可覆盖） | 依次走两个独立构建 |

平台支持矩阵（当前状态见各子项目 README）：

| 平台 | `qt/` | `rust/` |
|---|---|---|
| Linux / Windows / macOS | ✅ | ✅ |
| Android（arm64） | ✅ 真机验证（Android 16） | ✅ 真机验证（PHK110）：启动、VIEW 打开、SAF 文件/文件夹选择、翻页、抽屉、夜间模式 |
| WebAssembly | ✅ headless Chrome 实测 | ⚠️ 构建/打包/启动已验证；真实浏览器交互待复核 |
| iOS | 未验证 | 未验证（仅结构就绪） |

## 3. 核心数据模型

### 3.1 书籍解析结果

工作线程只返回纯数据，不直接触碰 UI 模型：

- `source`：原始 `.epub` 来源（路径或内存字节，Wasm/内容流用）；
- `entries`：规范化虚拟路径 → ZIP 实际条目；
- `title`、`version`（OPF 根元素 `@version`）；
- `spines`：书脊的虚拟路径列表（保留 `linear="no"` 以保证目录可达）；
- `toc`：递归 `TocEntry{title, link, children}` 树（link 为书内相对路径，可含 `#fragment`）；
- `tocRelDir`：nav/NCX 所在目录，仅用于旧式相对链接的兼容解析；
- `renditions`：全部 `rootfile` 及其标题（重复标题以 OPF 路径后缀区分），`renditionIndex` 为选中项；
- `htmlPaths`：manifest 中媒体类型为 XHTML/HTML 的条目集合（供预览判定）。

UI 线程在“应用书籍”时一次性提交：重建 spine 索引（重复路径后者胜出）、目录树模型、当前书状态并加载起始章；字节与图片缓存随换书清空。

### 3.2 虚拟路径规范化

ZIP 内路径与 URL 路径统一为“虚拟路径”：`/` 分隔、折叠 `.`/`..`（相对路径的前导 `../` 按 Qt `cleanPath` 语义保留）、去首部 `/`；EPUB 引用先做百分号解码再相对 OPF/NCX/nav/当前章节目录解析；章节内跳转先拆 `#fragment`，文件部分定位章节，片段交给分页锚点映射。

### 3.3 分页结果

每页为一屏高内容 + 锚点映射（fragment `id/name` → 页码，0 起，首次放置胜出）。两实现都只向 UI 提交当前页内容，整章不再形成纹理（详见第 8 节与各子项目文档）。

## 4. 打开书籍流程

1. UI 或命令行给出路径；`file:` URL 转本地路径并检查普通文件存在性（`content://` 例外，直接启动解析）。解析失败不得留下半套当前书状态（不覆盖旧书）。
2. 工作线程（Rust 版为 spawn 的线程，Qt 版为 `QtConcurrent`）打开源 ZIP 并建立条目索引：跳过符号链接；空的规范化路径不入表；重复规范化键后者胜出。目录占位条目照常入索引，读取为空（部分工具的目录类型标志不可靠）。
3. 从内存条目读取 `META-INF/container.xml`，收集全部 `rootfile/@full-path`（去重保序）并逐个读取其 OPF 的 `dc:title` 作为 rendition 列表；标题重复时对每项追加 ` (OPF路径去后缀)` 后缀区分；默认选第一个，可按索引重解析指定 OPF，完整解析只对选中项的 OPF 执行。缺 `container.xml`、无 rootfile 或选中 OPF 不可读 → 具体缺失项报错。
4. OPF 中读取：`dc:title`（首个非空者，缺失回退文件名且不写扩展名）；manifest 的 `id/href/properties/media-type`（`id` 必填，重复 id 后者胜出）；spine 的 `itemref` 顺序生成书脊（缺失清单项静默跳过，`linear="no"` 保留）。书脊为空 → 拒绝打开。
5. 目录：EPUB3 以 manifest 中 `properties` 含 `nav` 的条目定位导航文档（`epub:type` 含 `toc` 的 `nav` 优先）；EPUB2 以 `spine/@toc` 指向的 manifest 条目定位 NCX；EPUB3 无可用 nav（或 nav 解析为空）时回退到 NCX，且 `tocRelDir` 改为 NCX 目录。两来源都缺失时目录为空但开书仍成功。
6. GUI 线程收到结果后检查代次；过期结果直接丢弃（见各子项目文档的代次规则）。

## 5. 懒加载虚拟层

原则与安全边界（两实现一致）：只在解析时建立中央目录索引；每次按需读取只解压目标条目；不写缓存目录、不生成临时图片；原始 `.epub` 只保留一份。所有外部路径先规范化并只能通过条目索引命中；不存在的路径返回空/404，不读取 ZIP 外任何文件（无 zip-slip 落盘面）。

缓存预算（各自独立、非全局统一池）：成员字节 64MiB、成员解码图片 64MiB；切片/测量任务另有任务级缓存（Qt 版）或共享引擎缓存（Rust 版）。超限单条目：字节不入缓存仍可返回，图片解码结果入缓存。必须缓存解码图片而非仅压缩字节——分页测量反复建文档，实测某 151 图章节仅解码缓存即由约 10.1s 降至约 1.6s（Qt 版测量数据）。

## 6. 文本编码

章节与 OPF/nav/NCX 先按声明解码再交解析器：BOM 优先，其次 XML 声明 `encoding`，其次 `<meta charset>` / `<meta content="...charset=...">`（仅扫描开头 1024 字节），最后 UTF-8（非法时按 ASCII 占比在 windows-1252 与 GB18030 间回退）。

- Qt 版：UTF-8/16 与 GBK、Big5（生成映射表，坏字节按字节重同步）；Shift-JIS/EUC-JP/EUC-KR 未实现其声明解码（多为 UTF-8 时不受影响）。
- Rust 版：`encoding_rs` 全量 WHATWG 解码（含 Shift-JIS/EUC-JP/EUC-KR 与 GB18030）；未映射序列的容错策略为 encoding_rs 的 resync，与旧映射表在坏字节上可能有差异。

## 7. 章节加载与链接解析

章节加载：规范化并经索引检查 → 更新当前相对目录与章节索引 → 读章节原始字节 → 发出页面就绪 → 若已有视口指标在后台分页，否则先给单页兜底（Qt 版）/等待指标到达（Rust 版）。

链接解析（`loadPageByLink` 语义，两实现共用候选顺序）：

| 输入形态 | 解析方式 |
|---|---|
| `epub:///...`、`file:///...`、HTTP(S) URL | 取 URL path 百分号解码后规范化（fragment 由 UI 侧单独跟踪） |
| 相对 `href` | 依次尝试书根、目录文档目录、当前章节目录（首个命中索引或书脊者胜出） |
| 带 `#fragment` | 文件部分定位章节，片段交给分页锚点映射 |
| 纯片段 `#id` | 同章跳转：UI 先查已有锚点映射就地翻页；无映射时重载当前章并在分页结果中消费待处理锚点 |

无匹配时静默无操作（不报错、不改状态）。章节切换在首尾钳制，不绕回；由上一章返回时落到新章最后一页。

## 8. 超长章节分页（行为要求）

共性要求（实现机制见子项目文档）：

- 每页只渲染一屏高内容，无论章节多长，GPU 纹理约一屏高；
- 以真实视口宽高与字号测量贪心装页；超单页单元（长段落、表格、列表、图片）须再切分，图片按页宽/页高缩放，修复后每页实测高度须 ≤ 页高（单行/单图等极端单元可接受底部少量裁剪风险）；
- 块级容器递归展平，块元素各成单元，行内节点合并；脚注 `<aside id>` 等容器自身 id 传播到首个子单元并进锚点映射；
- 视口指标变化（尺寸/字号，250ms 防抖）触发重分页，位置恢复优先级：待处理 `#fragment` > 跳转末页 > 同章比例映射 > 首页；
- 已知边界：外部 CSS 在原生视图不执行（RichText 子集 / Rust 版支持子集 CSS）、SVG/MathML/ruby 受限；预览页由浏览器原生渲染无此限制。

## 9. 本地 HTTP 预览（行为规格）

- 仅绑定 `127.0.0.1` 随机端口（Wasm 不可监听，自动禁用）；切书不重绑端口，根 URL 进程内恒定；全部响应 `Cache-Control: no-store`；
- 路由：`/` 为当前书脊页别名（注入 `<base>` 修正相对链接），其余路径规范化后查索引（未命中 404，含穿越）；
- HTML 判定：后缀 xhtml/html/htm、或 manifest 媒体类型、或内容嗅探（开头 2048 字节含 `<html`）→ 以 `text/html; charset=utf-8` 返回并剥离 XML 声明；页面注入极简样式防图片溢出、强制横排、目录侧边栏（纯 CSS 复选框展开、链接直达；“仅标题页”书脊自动跳过直达正文页，跳过则丢弃原片段）、底部工具栏（上一章/下一章、书库浮窗、版本面板、字体缩放 50%–200% 并持久化）、每秒轮询 `/__epub_version` 自动刷新；
- 特殊端点：`/__epub_version`（已应用书籍计数）、`/__epub_open?path=`、`/__epub_rendition?i=`（均返回“打开中”页 + 轮询，种子为动作前计数）；
- 非页面条目按扩展名 MIME，缺失时魔数嗅探（JPEG/PNG/GIF/WebP），兜底 `application/octet-stream`；零字节条目 404；
- 安全边界：监听仅限本机回环，随机端口本身不是鉴权（同机其他进程可访问）；如需暴露到局域网须加会话令牌并重新评估监听地址（未做，默认保持回环）。

## 10. 设置与持久化（行为规格）

两实现共用大部分键，存储介质不同（Qt 版 `QSettings` 类目 `reader`；Rust 版 JSON 文件，见 `rust/TECH_DESIGN.md`）：

| 键 | 含义 |
|---|---|
| `lastBook` | 上次打开的书路径 |
| `lastFolder` | 上次书库文件夹 |
| `positions` | 书路径 → 章节索引（最多保留 100 本） |
| `pages` | 书路径 → 章节内页码（仅 Rust 版；与 `positions` 一起写，最多 100 本） |
| `fontSize` | 14–32px（桌面默认 20，移动默认 17，步进 2） |
| `dark` | 深色背景开关 |
| `renditionChoices` | 书路径 → rendition 索引（至多 100 本；无记录时多 rendition 书弹出选择） |

启动恢复顺序：命令行/打开方式初始书 > 本地存在的上次书；同时恢复书库文件夹，桌面缺失时扫描系统下载目录，移动端不自动扫描（以选择器授权为准）。Rust 版还恢复上次章节内的页码，在分页完成后应用并按实际页数钳制。

## 11. 验收基线（两实现共用）

以下语料与判定标准来自 Qt 版的实测记录（见 `qt/TECH_DESIGN.md` 第 16 节），Rust 版以同一语料复核：

| 场景 | 期望 |
|---|---|
| EPUB3 中文书（多章） | 分页封面按页缩放，重分页后每页 ≤ 页高 |
| EPUB2 大书（数十章） | 全部章完成分页，最大页数单章可达百页以上且不卡顿 |
| 无扩展名章节的书 | 应用内与浏览器预览均正常；多图章节解码缓存后分页秒级 |
| 标题页拆分型书 | 侧边栏跳转落到正文页；脚注 `<aside id>` 进锚点映射 |
| 多 rendition 合成书 | 应用内默认弹选择、浏览器侧边栏可切换、记忆后自动应用 |
| GBK/Big5 合成书 | 中文正确显示（Rust 版另加 Shift-JIS/EUC 语料） |
| 浏览器预览 | 根/任意深度 200 且 MIME 正确、穿越与缺失 404、切书同端口刷新、旧书路径 404 且 `no-store` |
| 存储 | 不向磁盘写解压副本（仅设置/字体类小文件） |

## 附录：子项目文档地图

| 文档 | 内容 |
|---|---|
| [`qt/TECH_DESIGN.md`](qt/TECH_DESIGN.md) | Qt 实现细节：`QTextDocument` 切片算法、双通道图片、QML 交互、QtConcurrent 代次、平台适配与全部验证记录 |
| [`rust/TECH_DESIGN.md`](rust/TECH_DESIGN.md) | Rust 实现细节：cosmic-text 行级分页与光栅化、Slint 状态机与手势、tiny_http 预览、平台矩阵与本轮验证 |
| [`qt/README.md`](qt/README.md) / [`rust/README.md`](rust/README.md) | 各自的构建与平台注意事项（双语） |
| [`CHANGES.md`](CHANGES.md) | 共享变更日志（条目标注所属实现） |
| [`docs/PROCESS.md`](docs/PROCESS.md) | 开发过程记录：2026-12-16 重写与双端同步的详细问题定位、根因与修复过程 |
