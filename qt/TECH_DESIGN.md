**简体中文** | [English](TECH_DESIGN.en.md)

# NestRead — EPUB 阅读器技术设计

版本：0.2.0  
适用代码：`main.cpp`、`epubreader.hpp/.cpp`、`qml/*.qml`、`CMakeLists.txt`  
开发验证环境：Qt 6.12.1、Linux x86_64；最低声明依赖 Qt 6.5


> **子项目说明**：本文档描述 `qt/` 子项目（C++/Qt 6 实现）的内部设计。双实现共享的行为规格（数据模型、打开流程、预览协议、验收基线）见根目录 [`TECH_DESIGN.md`](../TECH_DESIGN.md)；Rust 实现的设计见 [`../rust/TECH_DESIGN.md`](../rust/TECH_DESIGN.md)。

## 目录

- [1. 背景与目标](#1-背景与目标)
- [2. 总体架构](#2-总体架构)
- [3. 核心数据模型](#3-核心数据模型)
- [4. 打开书籍流程](#4-打开书籍流程)
- [5. 懒解压虚拟层](#5-懒解压虚拟层)
- [6. 章节加载与链接解析](#6-章节加载与链接解析)
- [7. 超长章节分页](#7-超长章节分页)
- [8. 图片资源双通道](#8-图片资源双通道)
- [9. 本地 HTTP 预览](#9-本地-http-预览)
- [10. QML 交互与持久化](#10-qml-交互与持久化)
- [11. 线程、代次与生命周期](#11-线程代次与生命周期)
- [12. 构建与平台依赖](#12-构建与平台依赖)
- [13. 错误处理](#13-错误处理)
- [14. 性能与内存预算](#14-性能与内存预算)
- [15. 已知限制与后续演进](#15-已知限制与后续演进)
- [16. 验证记录](#16-验证记录)
- [附录：对 QML 的接口](#附录对-qml-的接口)

## 1. 背景与目标

NestRead 是基于 Qt Quick 的轻量 EPUB 阅读器，同一套代码面向桌面与移动端。

设计目标：

- 支持 EPUB 2.0 与 EPUB 3.0 正文、目录和书内链接；
- 不引入浏览器内核，正文由 Qt `Text.RichText` 渲染；
- 避免把整章生成一张巨型 GPU 纹理，超长章节可稳定分页；
- ZIP 条目不落盘解压，首次打开和移动端运行不依赖可写缓存目录；
- 解析、分页测量和书库扫描不在 UI 线程执行；
- 桌面保留键盘、滚轮和拖放，窄屏提供触控翻页与足够大的触控目标。

非目标：

- 不实现完整 HTML5/CSS 布局引擎、JavaScript 或固定版式 EPUB 的交互执行环境；
- 不解析 PDF、MOBI、AZW3；
- 多 rendition 书籍可选择：默认第一个 `rootfile`，应用内对话框与浏览器侧边栏均可切换（见第 4、9 节）；
- 桌面入口要求本地文件路径；Android 的 `content://` 来源（选择器/打开方式）先拷贝到私有缓存再按本地文件处理（见第 12 节），不引入常驻的字节型书源抽象。`file://` 形式 VIEW 意图在作用域存储下无法直读，不在支持范围。

### 关键设计决策摘要

| 议题 | 选择 | 被排除的替代 | 理由 |
|---|---|---|---|
| 正文渲染 | Qt RichText（HTML4 子集） | WebEngine/WebView | 体积、移动端性能与定位不符；EPUB 正文多为子集内元素，缺失的高级排版对纯文本阅读影响有限 |
| 书籍存储 | 条目索引 + 懒解压 + LRU | 落盘解压缓存 / 整本常驻内存 | 无落盘权限与闪存写入；整本常驻有移动端内存上限风险 |
| 长章节分页 | C++ 按块测量切片、QML 只渲染一屏 | 整章单纹理 + `y` 偏移翻页 | 超过 GPU 纹理上限会空白且耗显存 |
| 图片供给 | 资源提供器（测量）+ 网络拦截（QML）双通道 | 抽取图片到临时目录 | 两类文档的图片加载路径本就不同，双通道可完全留在内存 |
| 浏览器预览 | 服务端注入轻量 UI（侧边栏/工具栏/轮询） | 独立前端 SPA | 与单二进制、零构建前端的定位一致；轮询成本可控 |

## 2. 总体架构

```text
┌──────────────────────────────────────────────────────────────┐
│ QML UI                                                       │
│ Main.qml / EPage.qml / ETreeView.qml / ChromeButton.qml …     │
│ Drawer、Dialog、Keys、Tap/Wheel、Settings                    │
└──────────────────────────────┬───────────────────────────────┘
                               │ properties / slots / signals
┌──────────────────────────────▼───────────────────────────────┐
│ EpubReader（QObject，GUI 线程）                               │
│ - tocModel / epubModel                                       │
│ - openBook、loadPage*、forward/backward                      │
│ - startSlicing、setViewportMetrics                           │
│ - readEntry / hasEntry / imageResource                       │
│ - QHttpServer 本地预览                                       │
└───────────────┬───────────────────────────────┬──────────────┘
                │ QtConcurrent                  │ 按需解压调用
┌───────────────▼───────────────┐   ┌───────────▼──────────────┐
│ 工作线程                       │   │ 虚拟 ZIP 条目层           │
│ parseBookFiles                 │   │ 条目索引 + 按需解压       │
│ sliceChapterPages              │   │ QZipReader(fileData)      │
│ scanFolderRecursive            │   │ LRU 字节缓存 + 图片缓存   │
└───────────────────────────────┘   └───────────┬──────────────┘
                                                │
                                        原始 .epub 文件

图片资源：
  QML Text ──► QQmlNetworkAccessManagerFactory 拦截 epub:// ──► 条目字节
  C++ Text ──► QTextDocument ResourceProvider    拦截 epub:// ──► QImage
```

主要文件职责：

| 文件 | 职责 |
|---|---|
| `main.cpp` | 应用初始化、QML 引擎、上下文对象、命令行初始书籍、QML 网络访问器工厂 |
| `epubreader.hpp` | 对 QML 暴露的属性/槽/信号，内部状态与数据结构 |
| `epubreader.cpp` | ZIP 索引、EPUB 元数据与目录解析、章节加载、分页切片、书库扫描、HTTP 服务、图片资源供给 |
| `qml/Main.qml` | 窗口、页面栈（状态条已并入阅读页脚） |
| `qml/EPage.qml` | 阅读页、翻页手势、目录/书库抽屉、对话框、设置与阅读位置 |
| `qml/ETreeView.qml` | `QStandardItemModel` 的树形列表委托和选择信号 |
| `qml/ChromeButton.qml` | 头尾栏共用的扁平按钮样式 |
| `qml/ProgressSlider.qml` | 页脚可拖动的整书进度滑块 |
| `res.qrc` | QML 与资源文件打包；不使用 `qt_add_qml_module` 重复注册同一批 QML |

## 3. 核心数据模型

### 3.1 书籍解析结果 `ParsedBook`

工作线程只返回纯数据，不直接触碰 QML 模型：

- `sourcePath`：原始 `.epub` 路径；
- `entries`：规范化虚拟路径 → ZIP 实际条目名；
- `title`、`version`；
- `spines`：书脊的虚拟路径列表；
- `toc`：递归 `TocEntry{title, link, children}` 树；
- `tocRelDir`：nav/NCX 所在目录，仅用于旧式相对链接的兼容解析。

GUI 线程在 `applyBook()` 中一次性提交这些数据：重建 `m_lookupIndex`、把目录树转成 `QStandardItemModel`、设置当前书状态并加载起始章。条目字节缓存和解码图片缓存随换书清空。

### 3.2 虚拟路径规范化

ZIP 内路径与 URL 路径统一为“虚拟路径”：

- 使用 `/` 分隔；
- 用 `QDir::cleanPath` 折叠 `.`、`..`；
- 去除首部 `/`；
- EPUB 引用先做百分号解码，再相对 OPF、NCX、nav 或当前章节目录解析；
- 章节内跳转先拆出 `#fragment`，只用文件部分定位章节，片段另行交给分页锚点映射。

内部约定：目录树节点的 `Qt::ToolTipRole` 保存目标链接（对应 role 3），显示文本保存在 `Qt::DisplayRole`。这是 `ETreeView` 与 C++ 模型之间的约定。

### 3.3 切片结果

```text
SliceResult
├── pages:   QStringList        每页一屏高的 HTML 片段
└── anchors: QHash<id, pageIdx> 片段 id/name → 页码（0 起）
```

`SliceContext` 是切片任务的只读快照，包含源 ZIP 路径、条目索引副本、`epub://` 基址、虚拟章节目录、页宽/页高、字体和任务级图片缓存。工作线程不读取正在变化的 `EpubReader` 成员状态。

## 4. 打开书籍流程

1. QML 或命令行给出路径；`openBook()` 通过 `localPath()` 将 `file:` URL 转为本地路径，并先检查普通文件是否存在。
2. `openBook()` 在 GUI 线程递增书籍代次计数并调用 `QtConcurrent::run(parseBookFiles)`。
3. `parseBookFiles()` 打开源 ZIP 并建立条目索引（跳过符号链接；空的规范化路径不入表）。
4. 从内存条目读取 `META-INF/container.xml`，收集全部 `rootfile/@full-path` 并逐个读取其 OPF 的 `dc:title` 作为 rendition 列表；默认选第一个（`openRendition(i)` 可按索引重解析指定 OPF），完整解析只对选中项的 OPF 执行。
5. OPF 中读取：
   - `dc:title` 作为书名，缺失时回退文件名；
   - manifest 的 `id/href/properties`；
   - spine 的 `itemref` 顺序生成 `m_spines`；当前实现保留 `linear="no"` 条目，以保持目录可达；
   - EPUB3 以 manifest 中 `properties` 含 `nav` 的条目定位导航文档；
   - EPUB2 以 `spine/@toc` 指向的 manifest 条目定位 NCX；EPUB3 无可用 nav 时也可回退到 NCX。
6. GUI 线程收到结果后检查代次；过期结果直接丢弃。有效结果进入 `applyBook()`，重建目录模型、设置书名与当前章，发出 `fileLoaded`，再加载指定章节。

ZIP 中的目录条目不保证类型标志可靠（部分工具写出 `0755` 而非 Unix 目录类型位）。内存虚拟层没有写文件冲突问题；真正有子条目的目录由完整虚拟路径存在性单独判断。

## 5. 懒解压虚拟层

### 5.1 原则

- 只在解析时建立中央目录索引；
- 每次按需读取时新建 `QZipReader(sourcePath)`，只解压目标条目，避免跨线程共享一个可变 `QIODevice`；
- 不写缓存目录、不生成临时图片、不保留数百个小文件；
- 原始 `.epub` 仍只在磁盘中保留一份。

`readEntry(rel)` 在 `m_storeMutex` 下查成员 LRU；未命中时按条目名解压。单条目大于预算时直接返回、不入缓存。换书或清空时同时清空字节缓存与图片缓存。

### 5.2 缓存构成

| 缓存 | 位置 | 单独预算 | 内容 |
|---|---|---:|---|
| 成员字节缓存 | GUI/HTTP/提供器 | 64 MiB | 已解压条目原始字节 |
| 成员图片缓存 | `imageResource()` | 64 MiB | 解码后的 `QImage` |
| 切片字节缓存 | 单次切片任务 | 64 MiB | 测量期间反复用到的条目 |
| 切片图片缓存 | 单次切片任务 | 64 MiB | 测量期间反复用到的图片 |

每路都是独立预算，理论峰值不是一个严格的全局上限；实际峰值取决于当前章和图片尺寸。该设计优先保证当前章测量与显示的速度，后续如需严格控内存，可改为共享全局预算。任务级缓存通过 `shared_ptr` 随任务存活，任务完成后由工作线程对象释放。

图片必须缓存解码结果，而不只是压缩字节：分页测量会在单元、整页和修复阶段反复创建 `QTextDocument`。在实测的 151 张图片章节中，仅缓存解码图片后，单章切片由约 10.1 秒降至约 1.6 秒。

### 5.3 安全边界

虚拟层不写文件，因此不存在传统 zip-slip 的落盘路径问题。所有外部路径仍先规范化：

- 书脊、目录和章节链接只能通过条目索引命中；
- HTTP 路径规范化后必须存在于索引中；
- 不存在的路径返回 404，不读取 ZIP 外的任何文件。

### 5.4 平台取舍

虚拟层只使用 Qt API（ZIP、图像、网络回复、HTTP 服务），没有平台专有挂载或临时文件方案：

- Linux 可用 tmpfs，但 Android 无 root 不能挂载；
- Windows 内存盘通常依赖驱动；
- macOS 建 ramdisk 需专用系统工具；
- iOS/Android 的主要风险不是磁盘权限，而是应用内存上限和闪存写入。

因此选择“索引 + 懒解压 + LRU”，而不是真内存文件系统或整本常驻内存。整本常驻对图文书可能达到数百 MiB，在移动端有被系统杀死的风险。

## 6. 章节加载与链接解析

`loadPage(rel)` 的处理顺序：

1. 规范化虚拟路径并通过 `hasEntry()` 检查；
2. 更新当前相对目录和章节索引；
3. 设置 `baseUrl = epub:///<章节目录>/`；
4. 从虚拟层读章节原始字节作为章节 HTML（不再注入任何外部样式，应用内 RichText 不执行外部 CSS）；
5. 发出兼容信号 `pageLoaded(html, baseUrl, rel)`；
6. 若已有视口指标，后台启动切片；否则先发出单页兜底结果，待指标到达后重切。

浏览器预览与应用内使用同一份原始章节字节；仅 HTTP 返回 HTML 时由 `previewHtml()` 内联一条极简样式（`img{max-width:100%;height:auto}`）防图片溢出，书籍自身样式表仍是主要排版来源。字节级插入（`</head>` 前、` <head...>` 后、`<body` 前）避免 DOM 来回转换破坏命名空间、SVG 和 doctype 的原始字节。

`loadPageByLink()` 支持：

| 输入形态 | 解析方式 |
|---|---|
| `epub:///...`、`file:///...`、HTTP(S) URL | 取 URL path 后规范化 |
| 相对 `href` | 依次尝试书根、目录文档目录、当前章节目录 |
| 带 `#fragment` | 文件部分定位章节，片段交给 QML 的待处理锚点 |
| 纯片段 `#id` | 同章跳转：QML 先查已有锚点映射就地翻页；无映射时由 C++ 重载当前章并在 `pagesReady` 消费待处理锚点 |

章节切换在首尾处钳制，不绕回。QML 视觉页到达首/尾时，才请求上一章/下一章；上一章完成后通过 `jumpToLast` 落到新章最后一页。

## 7. 超长章节分页

### 7.1 问题

早期做法把整章放进一个高度等于 `contentHeight` 的 `Text`，再用负 `y` 偏移显示当前页。纹理高度随章节无限增长，受 GPU 最大纹理尺寸限制，移动端还可能消耗大量显存。

当前 QML 每页只把一个页片段赋给高度等于容器高度的 `Text`。无论章节多长，应用内同时渲染的文本纹理约一屏高。

### 7.2 切片算法

入口为 `sliceChapterPages(htmlBytes, ctx)`：

1. 用 DOM 解析章节，定位 `body`；
2. 从顶层节点收集分页单元：容器元素递归展平，块级元素各成单元，行内节点合并，脚本/样式等不可见元素跳过；
3. 记录每个单元内所有 `id/name`，形成锚点清单（块单元收后代锚点；行内单元收行内节点锚点；容器如 `aside/div/section` 自身的 `id` 传播到其首个子单元，如脚注定义 `<aside epub:type="footnote" id="...">`）；
4. 用与正文相同页宽、字体的临时 `QTextDocument` 逐单元测高；
5. 按单元顺序贪心装页，上限为 `pageH - 2`；
6. 超过单页上限的单元单独处理：
   - 普通长段落/引用：按文本行范围切分，并用临时文档插片实测；
   - 表格：按 `<tr>` 分组后重新包回 `<table>`；
   - 有序/无序列表与定义列表：按列表项分组；
   - 图片：先在最终页 HTML 中按页宽/页高缩放；
7. 对每张已组装页按最终 HTML 实测；若仍超限且页内不止一个单元，把最后一个单元移到后续一页，重复直到符合上限；单单元页（典型为高封面图，行框高度会让实测高出图片本身）则按实测超出量迭代缩小图片高度预算直到符合上限；
8. 在所有页上生成图片缩放结果，再按最后的单元归属写锚点映射。

DOM 解析失败或无可用单元时，回退为整章 `QTextDocument` 按行切分；仍失败时退回整章单页。

### 7.3 视口指标与重分页

QML 在容器宽高变化或字体变化后以 250 ms 防抖调用 `setViewportMetrics(width-2*pad, height, fontPx)`。C++ 指标无变化时直接返回；变化时递增切片代次并重切当前章。旧结果返回后因代次不符而被丢弃。

QML 收到新页列表时按优先级恢复位置：

1. 待处理的 `#fragment`：查锚点映射；
2. `jumpToLast`：上一章返回时落到最后一页；
3. 同一章节重切：按旧页码比例映射；
4. 新章节：从第 1 页开始。

字体测量假设 QML 与切片器使用同一字体家族，仅像素大小不同。当前测量字体取 `QGuiApplication::font()` 并设置像素大小；如将来给正文设置自定义字体，必须把同一字体传到切片任务。

### 7.4 已知边界

- 单元高度相加与合并后排版可能有数像素到一行左右漂移，靠第 7.2 步的修复循环收敛；
- 按行切分的游标位置必须钳制在 `characterCount() - 1` 以内：最后一块的 `position + length` 等于 `characterCount()` 本身，直接传给 `QTextCursor::setPosition` 会告警并使选区为空（丢失末尾行组）；
- 超大表格的单行、单行内超大图片等极端单元可能仍略超一屏，当前接受该页底部少量裁剪风险；
- 外部 CSS 不在 RichText 中执行，因此页高以 RichText 的实际排版为准；
- SVG、MathML、`<ruby>` 等 HTML5 内容仍受 RichText 子集限制。

## 8. 图片资源双通道

同一份章节可能被三类文档消费：QML `Text`、分页测量 `QTextDocument`、浏览器页面。三者的资源路径不同，必须分开处理。

### 8.1 C++ 文档通道

`QTextDocument` 的默认资源提供器在构造器安装一次：

- 非 `epub` scheme 委托安装前保存的原提供器；
- `epub` scheme 转发给当前活动 `EpubReader::imageResource()`；
- 活动指针在构造时设置、析构时清除。应用当前只有一个长期存活的 reader；
- 切片测量文档使用文档级提供器和任务快照，避免切换书籍时读到新书条目。

`imageResource()` 先查解码图片 LRU，未命中才走成员字节缓存解压和解码。

### 8.2 QML Text 通道

`QQuickText` 的内联图片不走普通 `QTextDocument` 文件路径，而是通过 QQmlEngine 的 `QNetworkAccessManager` 创建 `QQuickPixmap` 任务。因此 `main.cpp` 安装 `EpubNetworkFactory`：

- `epub://` 请求由 `EpubReader::dataForUrl()` 从虚拟层取字节；
- 成功回复为内存 `QNetworkReply`；
- 缺失或不可解码内容也必须“成功”返回一张 1×1 透明 PNG。

最后一个约束来自 Qt 6.12 的实际缺陷：QML 还会把样式 `<link>` 当作图片资源请求；一旦 pixmap 任务以解码错误结束，`QQuickText::resourceRequestFinished()` 的重入路径会访问已删除的任务并崩溃。应用侧把所有 `epub://` 请求都变成成功图片回复后，可避开该错误完成路径。不要把这里的“成功应答”改成网络错误返回，除非先在目标 Qt 版本回归验证。

## 9. 本地 HTTP 预览

- `QTcpServer` 只绑定 `LocalHost` 随机端口，`QHttpServer::bind()` 接管后形成 `serverUrl`；
- `/` 由显式路由处理，其他任意深度路径由 `setMissingHandler` 兜底，避免按目录深度枚举路由；
- 空路径返回当前书脊页；
- XHTML/HTML 在返回前由 `previewHtml()` 内联极简图片约束样式；不再提供任何合成 CSS 文件；
- 根路径 `/` 是当前书脊页的别名，浏览器会按根目录解析其相对链接，故该页额外注入 `<base href="/<章节所在目录>/">`；按真实 ZIP 路径访问时不注入，浏览器原生相对解析与片段跳转（含同页脚注锚点）即正确；
- 每页注入目录侧边栏（`buildTocSidebarHtmlForBook()` 在解析线程由当次解析数据构建并随 `ParsedBook` 带回缓存，换书时仅赋值——标题页嗅探需逐条读 spine 条目，不再在 GUI 线程执行）：`<input type=checkbox>` + 标签按钮 + `<aside>` 兄弟结构驱动纯 CSS 展开/收起，无需 JavaScript 且保持 XHTML 良构；链接为绝对服务路径（逐段编码）直达章节/片段。个别书把每章拆成“仅标题的书脊页 + 正文页”，侧边栏链接会自动跳过纯标题页（正文文本 ≤80 字且不含图片）指向其后第一个正文页（被跳过时丢弃原片段）；
- 切换书籍不重绑端口，根 URL 在整个进程生命周期内有效；所有响应带 `Cache-Control: no-store`，避免同路径异书内容被浏览器缓存。预览页内联脚本每秒轮询 `/__epub_version`（书籍成功应用时递增的计数），变化时自动 `location.replace("/")` 刷新到新书当前章；脚本特意不含 `<` 与 `&` 以保持 XHTML 良构、无需 CDATA。脚本以服务端渲染的当前计数为种子，避免“切换在首次轮询前完成导致基准值被新值覆盖”的竞态；
- 多 rendition 时侧边栏顶部显示版本切换（当前版本加粗，其余链接到 `/__epub_rendition?i=N`，与书库打开端点同样的“打开中”页 + 轮询刷新），底部工具栏另有“版本”按钮弹出版本面板（与侧边栏共用端点）；两版标题相同时以 OPF 路径后缀区分（如 `EPUB/package` / `EPUB/package-braille`）。应用内“记住上次版本”的自动应用每本书只执行一次，浏览器端发起的切换不会被它覆盖回去；
- 每页底部工具栏含上一章/下一章（按当前页在书脊中的位置生成绝对链接，首尾为禁用态）、书库与字体按钮。书库为右侧浮动面板（列表来自应用内书库模型），点击条目经 `/__epub_open?path=...` 让应用打开该书并由轮询刷新；字体面板缩放根字号（50%–200%，`localStorage` 持久化，em 型排版跟随，固定 pt 字号不跟随）；
- HTML 页面显式以 `text/html; charset=utf-8` 返回并剥离开头的 XML 声明（`application/xhtml+xml` 会让部分浏览器直接下载为文件而不是渲染页面）；页面判定不只看后缀：还结合 manifest 的 `application/xhtml+xml`/`text/html` 媒体类型集合（章节条目可能没有 `.xhtml` 扩展名）与内容嗅探（开头出现 `<html`），非页面条目在 MIME 未知时按魔数嗅探常见图片格式；禁缓存头在 `servePath()` 内统一施加，因为缺省处理器返回的响应不经过 after-request 处理器；
- 预览强制横排以与应用内 RichText 一致：内联 `html{-epub-writing-mode:horizontal-tb !important;writing-mode:horizontal-tb !important}` 覆盖书籍样式中的竖排声明（如同时引入 horizontal.css 与 vertical.css 的日文书，支持 `-epub-` 前缀的浏览器会竖排）；
- 其他条目按扩展名通过 `QMimeDatabase` 决定 MIME；
- 请求路径规范化后查索引，未命中统一 404。

安全边界：监听仅限本机，但随机端口本身不是鉴权。同一主机其他本地进程在服务运行期间也可能访问；若未来需要更强隔离，应增加每次启动的随机会话令牌。

## 10. QML 交互与持久化

### 10.1 页面结构

- `Main.qml` 以 `StackView` 承载单个阅读页；原窗口底部状态条已删除，书名、忙碌指示、时钟与服务器入口并入 `EPage.qml` 页脚；
- `EPage.qml` 包含正文区、目录抽屉、书库抽屉、文件/文件夹选择、关于、错误对话框和遮罩忙碌层；页眉/页脚可隐藏（中央带点按切换，桌面 5 秒空闲自动隐藏，鼠标活动恢复），两条栏放在固定高度的 `Item` 中，隐藏不会改变正文视口；
- `ChromeButton.qml` 为头尾栏共用的扁平按钮（圆角悬停/按下填充，无胶囊底色）；
- `ETreeView.qml` 负责展开指示、整行选择和桌面悬停信号，行点击只在指示区切换展开，在其余区域选择并发出 `itemSelected(display, path)`。

### 10.2 响应式策略

- 以窗口宽度 `<= 640` 作为紧凑模式阈值；
- 紧凑模式使用更小页边距、更高触控行（44px）和 40px 扁平按钮；
- 头尾栏在所有平台都可隐藏：中央带（纵向 30%–70%）点按切换；桌面端每秒检查一次空闲时间，5 秒无操作自动隐藏，指针在正文或保留带移动、滚轮/点按即恢复。头尾栏保留布局高度，隐藏只改背景与内容，不改变正文视口（不触发重分页）；
- 正文最大行宽 920px 居中（页边距紧凑 14 / 桌面 40）；
- 布局仿 Foliate：页眉左侧「目录」、居中书名、右侧忙碌槽/夜间/菜单；页脚为 `‹` + 可拖动进度滑块 + `›`（滑块上方显示章节/页码；拖动中每 150ms 节流追逐手指：同章翻叶、跨章 `loadPageByIndex` 并滑入，拖动期间隐藏忙碌遮罩；释放时按 `floor(进度×章数)` 落到最终位置）。菜单含书库、浏览器预览、全屏、版本、字号与关于；原页脚按钮、时钟与 `Main.qml` 状态条已移除；
- 左右 28% 点击区翻页，滚轮以 180 ms 节流避免一次滚动跨多页；
- 章节内翻页带 3D 翻叶动画：旧页在 `flipLayer` 里绕内容侧边以 `Rotation(axis=(0,1,0))` 翻转（下一页从右缘向左翻、上一页从左缘向右翻），目标页在下层先行切换；旋转后半程的镜像背页位于容器外被裁剪不可见，另有随角度变化的遮罩阴影。动画可打断：再次翻页会立即结束当前翻叶并开始下一次（支持快速连续翻页），300 ms `InOutQuad`；跨章节切换不做翻叶动画。重分页（`pagesReady`）会立即结束进行中的翻页；
- 删除早期无限颜色/透明度动画，避免移动端持续重绘。

### 10.3 `QSettings`

设置类别为 `reader`，保存：

| 键 | 含义 |
|---|---|
| `lastBook` | 上次打开的书路径 |
| `lastFolder` | 上次书库文件夹 |
| `positions` | JSON 字符串：书路径 → 章节索引，最多保留 100 本 |
| `fontSize` | 14–32 px |
| `dark` | 深色背景开关 |
| `renditionChoices` | JSON 字符串：书路径 → rendition 索引（至多 100 本）；无记录时打开多 rendition 书籍会弹出选择对话框 |

启动顺序是：命令行初始书优先，其次本地存在性检查通过的上次书；同时恢复书库文件夹，缺失时扫描系统下载目录。章节位置在 `currentChapterChanged` 时保存。

## 11. 线程、代次与生命周期

| 工作 | 线程 | 失效控制 |
|---|---|---|
| 书籍解析 | `QtConcurrent` | `m_bookGeneration` |
| 章节切片 | `QtConcurrent` | `m_sliceGeneration` |
| 书库扫描 | `QtConcurrent` | `m_folderGeneration` |
| 模型构建、章节读取 | GUI | 结果一次性提交 |
| HTTP 请求 | GUI 事件循环 | 索引与缓存互斥保护 |
| 图片提供器 | GUI 与切片工作线程 | 虚拟层互斥、快照索引 |

三类代次计数互相独立。快速连续换书、连续改视口指标时，旧任务可继续完成计算，但结果不会覆盖新状态。

`busy` 由解析/切片/扫描三路在飞标记（`m_parseBusy`/`m_sliceBusy`/`m_folderBusy`）派生（`refreshBusy()`），各任务在当前代次完成时仅清除自身标记。旧版单一布尔 + 扫描完成时“仅当从未解析过书才清忙”的规则会在“书已打开时变更书库目录”后让忙碌遮罩永久残留、UI 假死，已修复（Rust 版同步采用三标记模型）。

全局默认资源提供器通过活动 reader 指针访问当前书。切片路径不依赖活动 reader，而是使用任务快照，因此旧切片在数据层面不会误读新书；其结果仍由代次检查丢弃。

## 12. 构建与平台依赖

CMake 依赖：`Core`、`CorePrivate`、`Quick`、`Xml`、`Network`、`HttpServer`、`Concurrent`。

- `CorePrivate` 仅因公共 API 没有 ZIP reader，必须包含 `<QtCore/private/qzipreader_p.h>`；这是当前最大的 Qt 版本耦合点；
- QML 通过 `res.qrc` 以 `qrc:/qml/...` 加载，不额外生成 QML 模块；
- Windows/macOS 设置了 GUI/Bundle 属性；
- Android（`ANDROID` 时生成 deployment settings；包名/SDK 版本/权限/图标等由 `CMakeLists.txt` 的 `QT_ANDROID_*` 目标属性固定，不随本机 SDK 平台漂移；清单与图标在 `android/` 包模板目录，含 EPUB 的 VIEW「打开方式」过滤器；已在 Android 16 arm64 真机验证，细节见下方同节条目）：
- iOS 尚未验证，使用前必须确认目标 Qt kit 提供 CorePrivate 头与库；
- WebAssembly（`CMAKE_SYSTEM_NAME=Emscripten`）的适配与限制：
  - **字体**：Wasm 字体数据库只有 Qt 内置的 DejaVu Sans/Mono（本地字体 API 仅 Chromium 且需权限），中文一律渲染为方框乱码。构建时仅该目标把 `fonts/fonts.qrc`（Droid Sans Fallback，Apache-2.0，见 `fonts/DroidSansFallbackFull-NOTICE.txt`）编入资源，`main.cpp` 在该平台用 `QFontDatabase::addApplicationFont` 注册并追加到应用字体族列表；
  - **文件来源**：文件对话框/拖放给出的 `weblocalfile:` Blob 不能在工作线程按路径重开（`QWasmFileEngine` 构造时在 `qstdweb::File::size()` 触发 emval 断言 `invalid handle: N` 致整个应用退出）。Wasm 下 `startParse()` 在 GUI 线程一次性读入整书字节，之后解析、懒解压与图片供给全部走内存 ZIP（`ParsedBook::sourceData`）；`QFileInfo` 也不再碰该路径；
  - **线程**：Wasm 下解析、切片、书库扫描均同步在 GUI 线程执行（不使用 QtConcurrent），以避开工作线程碰 Blob/GUI 字体的影响，代价是大章节切片时界面短暂阻塞；桌面/Android 仍走工作线程；
  - **Asyncify**：读取 Blob 需要主线程阻塞在 JS Promise 上（JSPI 或 Asyncify 1）。常用 `wasm_multithread` kit 的 `wasm-jspi` 特性为禁用，故 `CMakeLists.txt` 对 Emscripten 目标显式加 `-s ASYNCIFY -Os` 链接选项；
  - **预览服务**：浏览器不能监听 TCP/WebSocket 端口，`QHttpServer` 在 Wasm 下根本不创建（`m_httpServer` 为空指针），不尝试 `QTcpServer::listen()`；
  - **编码**：章节与 OPF/nav/NCX 先按 XML 声明/meta charset 解码（`decodeChapterText()`）再交 DOM 解析，因为 `QDomDocument` 的字节流读取只认 UTF-8/16 且无 ICU 的 Qt 构建也没有 GB18030/Big5 转换器；GBK/Big5 用 `legacycodec_tables.h` 的生成映射表，Shift-JIS/EUC-JP/EUC-KR 尚未实现；
  - **部署**：multithread kit 运行时在应用代码之前就需要 `SharedArrayBuffer`，静态服务必须发 COOP/COEP 头，否则停在 Loading（与本应用代码无关）；singlethread kit 无此要求；
- Android 的适配与限制：
  - **构建（命令行）**：必须 JDK 17（本机系统 Java 为 8，Gradle 会失败）；Qt 工具链用 `ANDROID_NDK_ROOT` 定位 NDK 工具链（误传 `ANDROID_NDK` 会回退宿主机编译器，目标类型不对而在部署设置生成阶段报 “not a valid android executable target”）；还需 `QT_HOST_PATH`（桌面 kit）、`QT_ANDROID_ABIS` 与 `QT_USE_TARGET_ANDROID_BUILD_DIR=ON`。完整命令见 README；
  - **窗口与嵌边**：`Main.qml` 对移动平台使用全屏尺寸（早期 80%×85% 在 Android 16 自由窗口下被保留，逻辑宽度只剩 ~283dp 使紧凑页脚溢出）；用 `SafeArea.margins` 给页眉/页脚让出状态栏与手势条；`main.cpp` 在 Android 固定浅色 `ColorScheme`，使 Qt 同步状态栏深色图标（应用内深色模式只改阅读页配色）与 Material 控件配色一致。系统栏主题另在 `android/res/values/styles.xml` 声明 `windowLightStatusBar`；
  - **紧凑布局**：页脚改为导航条（‹/进度滑块/›），按钮统一为扁平 `ChromeButton` 并限宽（Material 非 flat 按钮在 ToolBar 内是浅色胶囊配白色前景文字，对比度几乎不可读）；页眉深色/全屏按钮改用文字「夜间/日间」「全屏」（`☾/⛶` 在 Android 默认字体中缺字形显示方框），全屏按钮在移动端隐藏；移动端默认字号 17px；
  - **栏高**：移动端页眉 46dp、页脚 48dp（另加安全区让距），桌面页眉 46dp、页脚 44dp；原 `Main.qml` 32dp 状态条已删除。低于 Material 默认工具栏高度；
  - **滑动翻页**：正文区 `DragHandler`（`CanTakeOverFromAnything`，越过样式拖拽阈值后接管点按）累计 `translation` 增量，在释放时按方向判定：水平位移 ≥ max(48dp, 12% 页宽）且横向占优时左滑下一页、右滑上一页，竖向滑动不翻页。注意释放时刻 `translation` 已被清零，必须用累计增量判定（已实测）；
  - **返回键**：Android Back 以 Escape/Backspace 到达 `Page.Keys`，依层级关闭对话框→抽屉→翻页动画→隐藏工具栏，顶层才放行退出（此前直接关窗退出，抽屉开着也一样）；
  - **文件来源（SAF）**：作用域存储下按路径扫 `/sdcard/Download` 无权限，书库改走系统选择器授权：文件夹选择取 `selectedFolder` 的 tree URI（早期误用 `currentFolder`，在 Android 上恒为初始的应用私有目录，选中 Download 也扫不到书），`QDir` 经 Qt 内容引擎枚举 tree URI 得到文档 URI；单文件与文件夹条目都经 `content://` 用；
  - **content 拷贝缓存**：`content://` 书籍在解析工作线程一次性拷贝到 `files/books/` 私有缓存（按 URI+大小+修改时间指纹、保留最近 3 本）后按本地路径懒解压，避免每条目重开 Provider 流、并发打开卡顿与授权过期。Qt 文件引擎只认 DocumentsProvider 形式 URI，OEM 文件管理器自有 Provider（如 ColorOS `content://com.coloros.filemanager/root/...`）需回退到 JNI `ContentResolver.openInputStream` 拷贝（`copyContentUriViaResolver`）；
  - **打开方式（VIEW）**：清单注册 `application/epub+zip` 与 `.epub` 后缀 octet-stream 两种过滤器；冷启动时 `main.cpp` 经 JNI 读取 Activity 的 VIEW intent 数据的 URI 作为初始书。QtActivity 不转发 `onNewIntent`，应用运行中再次用打开方式调起不会切换书籍（限制，未处理）；
  - **权限**：只声明 INTERNET（Qt 模块默认仍加 `WRITE_EXTERNAL_STORAGE`，Android 10+ 为空操作），不申请存储权限，完全依赖 SAF 逐文件/整树授权；
  - **本地预览**：与桌面相同在本机回环监听，手机浏览器可打开；菜单中的「浏览器预览」在手机上同样有效。

推荐桌面构建：

```bash
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build -j
./build/appnestread [path/to/book.epub]
```

## 13. 错误处理

| 情形 | 行为 |
|---|---|
| 源文件不存在 | `errorOccurred`，不启动解析 |
| ZIP 不可读 | 工作线程返回错误，GUI 弹窗 |
| 缺 `container.xml`、`rootfile` 或 OPF | 返回具体缺失项错误 |
| 书脊为空 | 拒绝打开并报错 |
| 章节条目不存在 | `errorOccurred`，不发出该页结果 |
| XHTML 非良构 | 切片回退整章按行切分 |
| 图片缺失/不可解码 | C++ 文档得到空资源；QML 通道得到 1×1 透明图，不让任务报错 |
| HTTP 路径不在索引 | 404 |
| 快速换书/改窗口 | 代次过期结果丢弃 |

所有面向用户的失败路径尽量不留下半套当前书状态；解析失败不调用 `applyBook()`。

## 14. 性能与内存预算

- 开书只读中央目录和少量元数据文件，成本与书内条目数相关，与总解压体积无关；
- 章节打开只解压当前章和逐步用到的图片；
- 分页测量生成页列表后，QML 不再对整章做排版；
- 已解码图片缓存是关键优化，避免每个测量文档重复解码；
- 缓存预算：成员字节 64 MiB、成员图片 64 MiB、单次切片字节 64 MiB、单次切片图片 64 MiB。图片按 `QImage::sizeInBytes()` 计量，条目按解压字节计量；
- 超大单条目不进入成员字节缓存，但仍可被单次读取和返回。

当前缓存不是统一预算池：同一图片可能同时存在于成员与切片缓存中，重复开书、旋转或改字号时可能存在短暂重复占用。正常阅读分页只渲染一屏，章节 HTML 本身也不再形成整章纹理。

## 15. 已知限制与后续演进

1. **RichText 子集**：当前 Qt `QTextDocument` 解析器没有 `<svg>`、MathML、CSS 选择器、flex/grid/float 等能力。若要扩充，应在喂给 RichText 前做翻译：语义标签降级、SVG 栅格化、有限 CSS 内联；完整保真则需 WebEngine，属于另一类产品取舍。
2. **本地路径来源**：虚拟层以源文件路径反复打开 ZIP。Android `content://` 书籍在打开时整本拷贝到私有缓存（见第 12 节），内存复杂度有界（缓存保留最近 3 本）；若接 iOS 等其他字节型来源，同理需在打开时落地或把 `SliceContext`/书源抽象为“路径或只读字节”，避免把大书整本塞入内存。
3. **全局内存预算**：可把成员和切片缓存改成共享预算池，避免多级缓存重复占用。
4. **CorePrivate**：可评估 vendored ZIP reader 或自研中央目录解析，以降低 Qt 私有 API 耦合；必须处理目录条目、符号链接、UTF-8 文件名与损坏 ZIP。
5. **移动构建**：Android 构建/运行已在真机验证，但 Release 签名 APK/AAB 与多 ABI（当前仅 arm64-v8a 构建配置）未验证；物理旋转横屏未通过 adb 触发（ColorOS 忽略 `user_rotation`），横屏走与字号变化相同的 resize→重分页路径（已实测）；iOS 仍需验证 CorePrivate 与沙盒文件选择流程；
6. **Wasm 遗留**：文件夹选择对话框在 Wasm 上无目录选择实现（书库仅能靠单文件打开）；章节切片主线程同步执行，大书可能有可见卡顿；Shift-JIS/EUC-JP/EUC-KR 编码章节尚未解码（日文/韩文 EPUB 多为 UTF-8 时不受影响）；全屏按钮图标字形（⛶）在内置字体中缺失，仅桌面系统字体下正常。
7. **预取**：可只预取相邻章节的页列表或图片，不应预解压整书。
8. **HTTP 鉴权**：本地预览如需暴露到可信局域网，必须加令牌并重新评估监听地址；默认保持本机回环。

## 16. 验证记录

构建与静态检查：

- Qt 6.12.1 下全新 Release 构建与仓库 Qt Creator Debug 构建均通过；
- `qmllint` 无错误性问题；上下文属性 `backEnd` 与 TreeView 委托静态类型有已知提示。

分页与链接（600×800、20px 视口，逐章切片后逐页实测高度）：

| 书籍 | 结果 |
|---|---|
| EPUB3 中文书（16 章） | 封面经图片通道量得完整高度 1448，按页缩放后 792；重分页至 360×640/24px 后仍符合页高 |
| EPUB2 大书（74 章） | 全部章完成切片，最大 164 页，所有页实测 ≤797px；总扫描约 4.3 秒 |
| EPUB3 技术书（22 章） | 全部章完成切片，最大 22 页，锚点映射正常 |
| 无扩展名章节的 EPUB2 书（46 章） | 浏览器与应用内均正常（见下方浏览器项）；单章 151 图章节在解码缓存优化后由约 10.1s 降至约 1.6s |
| 标题页拆分型书（36 章） | 修复单单元封面图行框溢出后最大页高 798px；脚注 `<aside id>` 已进锚点映射 |

浏览器预览（Chrome 真实渲染驱动 + HTTP 请求核查）：

- 根路径、任意深度的 XHTML/CSS/图片均 200，MIME 正确；HTML 以 `text/html` 返回（修复 `application/xhtml+xml` 被部分浏览器下载的问题）；穿越与缺失路径 404；
- 目录侧边栏可展开，链接跟随均 200；本类书的“仅标题页”在侧边栏中自动跳过直达正文页（见第 9 节）；
- 上一章/下一章导航、字体面板缩放（50%–200% 并持久化）、书库面板点击换书后自动刷新均在真实 Chrome 中点验通过；
- 同端口换书：版本端点递增、根内容更新、旧书独有路径 404、新书路径 200、响应带 `no-store`；
- 多 rendition 合成书（两 rootfile，EPUB3 甲版 + EPUB2 乙版）：应用内自动弹出选择对话框，`openRendition(1)` 后标题/正文标记切换正确；浏览器侧边栏版本链接经端点切换后根页面内容随之更新；单 rendition 书无版本区、无回归；
- 无扩展名章节书的全部书脊条目经浏览器请求均为 `text/html` 且带侧边栏；
- 已回归 `epub://` 图片错误任务触发 Qt 崩溃的问题，修复后无崩溃。

存储与启动：

- 清空缓存目录后运行，`~/.cache/nestwhile` 下只生成 QML bytecode cache，没有书籍解压目录；
- 多本书 GUI 离屏启动均存活，日志无 QML 图片错误与游标越界警告。

WebAssembly（Qt 6.12.1 `wasm_multithread` kit，headless Chrome 实测，静态服务器带 COOP/COEP 头）：

- 修复前复现：界面与正文中文全部为方框（仅 DejaVu 字体）；经文件选择打开书籍必现 `Qt for WebAssembly: appnestread Application exit (Assertion failed: invalid handle: 226)`，栈为工作线程 → `QWasmFileEngine` 构造 → `qstdweb::File::size()`；
- 修复后：界面与正文中文正常；UTF-8、GBK、Big5 三本合成书均正确显示；3.9 MiB 真实 EPUB 的封面图片、翻页至末页（4/4）、目录抽屉跳转均正常，无崩溃；
- 无 COOP/COEP 头时应用在自身代码运行前即因 `SharedArrayBuffer` 不可用停在 Loading（kit 级要求，已在 README 注明）；
- 桌面 Debug 构建与离屏运行无回归，桌面本地预览服务仍正常（Wasm 下不构造 `QHttpServer`）。

Android（Qt 6.12.1 `android_arm64_v8a` kit + NDK 29 + JDK 17，PHK110/Android 16 真机，arm64）：

- 命令行从零配置构建成功（过程中定位到 `ANDROID_NDK_ROOT`、`QT_HOST_PATH`、`QT_ANDROID_ABIS`、`QT_USE_TARGET_ANDROID_BUILD_DIR` 与 JDK 17 五个易错点，见第 12 节）；旧包名 `org.qtproject.example.appnestread` 由 `com.nestwhile.nestread` 取代（数据不迁移）；
- 修复前复现：窗口 990×2355 非全屏、页脚按钮溢出（A+ 在屏外、‹/› 文字白底浅胶囊上不可见）、深色切换键方框、返回键关抽屉时直接退出、书库恒空（默认扫应用私有 Download + 文件夹选择误用 `currentFolder`）；
- 修复后：全屏启动且状态栏深色图标可读；选 Download 文件夹（tree URI）扫出全部 30 余本真实书籍；点书经拷贝缓存打开（`files/books/` 可见缓存文件、`lastBook` 为缓存路径，重启自动恢复）；文件选择器单文件打开正常；
- 文件管理器中选中 GBK 测试书经「打开方式」冷启动 NestRead 并正确显示（ColorOS Provider URI 走 JNI 拷贝兜底；adb shell 无权授予该 URI，故以文件管理器真实流程验证）；
- 点按边缘翻页、中央点按隐藏/呼出工具栏、A−/A+ 改字号并重分页保持位置、夜间模式切换均正常；返回键先关抽屉、再次按退出；
- 未覆盖：物理旋转横屏（adb 无法触发，ColorOS 忽略 `user_rotation`）、Release 签名包、多 ABI 构建。

滑动翻页与栏高（Wasm headless Chrome 与 Android 真机竖/横屏实测）：左滑下一页、右滑上一页、竖滑不翻页、点按翻区仍可用；移动端栏高收薄（桌面/Wasm 非移动端不变）。DragHandler 需累计 translation 增量——释放时 translation 已清零，初版直接读 translation 不翻页，已修正。

关于弹窗（三端共用同一 QML，已在桌面离屏（640×510 窗口）、Wasm（1100×800 / 500×700 / 800×360）与 Android 真机（竖屏+横屏）逐项截图验证）：

- 旧实现 `ScrollView + TextEdit(width: parent.width)` 把编辑器宽度绑到滚动区 contentItem（最长未折行行宽），三端都横向溢出裁切；Android Material 下横屏时弹窗按 Page 高度（扣除页眉页脚后仅 ~200dp）计算，扣掉标题/页脚/内边距后内容区为零，弹窗为空白；
- 改为 `Flickable + Text`：Text 宽度 = 视口宽度 − 12dp（滚动条栏距），正确折行；弹窗尺寸按窗口宽高计算（经 Page 的 `winW/winH` 读取真实窗口尺寸——Popup 自己的 `Window.window` 指向弹窗自身窗口，不能用来给弹窗定尺寸），矮窗口取 94% 高、桌面上限 620dp；`onOpened` 重置滚动位置，每次从变更日志顶部打开；
- 内容顶部新增「**NestRead** + 版本」页眉与简介、显式可读链接色 `#1976d2`（Material 默认链接色近白）、自定义「确定」页脚按钮（替代各样式下尺寸不一的标准 OK 按钮，移动端 48dp 高）；
- 桌面端选中复制由 TextEdit 换为 Text 后不再支持鼠标选字（`Text` 无 `selectByMouse`），链接点击仍可用 `Qt.openUrlExternally`；正文颜色跟随弹窗调色板（深色系统主题可读）。

### 同步修复（0.3.0，2026-12-16）

随 Rust 版开发同步回 Qt 版的修复（真实设备 PHK110 / Android 16 回归通过）：

- **书库切换卡死**：单一 `busy` 布尔 + 扫描完成时“仅当从未解析过书才清忙”的规则，在书已打开时变更书库目录会让忙碌遮罩永久残留。改为解析/切片/扫描三路在飞标记派生（`refreshBusy()`），各任务完成只清自身标记。
- **侧边栏构建移至解析线程**：`buildTocSidebarHtmlForBook()` 在 `parseBookFiles` 内构建并随 `ParsedBook::tocSidebarHtml` 带回，`applyBook` 仅赋值——标题页嗅探不再阻塞 GUI 线程。

详细过程见 [`../docs/PROCESS.md`](../docs/PROCESS.md)。

## 附录：对 QML 的接口

属性：`tocModel`、`epubModel`、`bookTitle`、`bookPath`、`currentChapter`、`chapterCount`、`busy`、`serverUrl`、`baseUrl`、`libraryCount`。

主要槽：`openBook(path, chapter)`、`openRendition(index)`、`parse_epub(path)`、`loadFolder(dir, depth)`、`loadPageByToc(link)`、`loadPageByLink(link)`、`loadPageByIndex(index)`、`forward()`、`backward()`、`setViewportMetrics(w, h, fontPx)`、`clearAll()`、`aboutInfo()`。属性另有 `renditionTitles`、`currentRendition`。

主要信号：`pagesReady(pages, anchors, name)`、`pageLoaded(data, baseUrl, name)`、`fileLoaded(title)`、`folderLoaded()`、`errorOccurred(message)`、`about(info)` 以及各属性的 `*Changed`。

其他公开方法（供嵌入方/测试调用，非 QML 常规入口）：`fileExists(path)`、`imageResource(url)`、`dataForUrl(url)`。
