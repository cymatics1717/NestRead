**简体中文** | [English](PROCESS.en.md)

# 开发过程记录：Rust 重写与双端同步（2026-12-16）

本文记录 0.3.0 周期内从 Qt 单实现到 `qt/` + `rust/` 双子项目、以及随后一系列真机/桌面问题的定位与修复过程，按时间顺序排列。行为规格本身见 [`../TECH_DESIGN.md`](../TECH_DESIGN.md)，各实现细节见 [`../qt/TECH_DESIGN.md`](../qt/TECH_DESIGN.md) 与 [`../rust/TECH_DESIGN.md`](../rust/TECH_DESIGN.md)；版本变更条目见 [`../CHANGES.md`](../CHANGES.md)。

## 0. 背景与总体路线

起点是问题“能否换成 Rust 且保持多平台”。结论与选型：

- UI 框架选 **Slint**（声明式、原生覆盖桌面/Android/iOS/Wasm）；排除 egui（交互模型弱）、Tauri（WebView 路线且无 Wasm 目标）。
- 正文渲染自研：cosmic-text 塑形测高 + 行级装页 + 光栅化页面图，测量与绘制共用同一引擎（Qt 版的 `QTextDocument` 修复循环在 Rust 侧无对应实现，行级装页由构造保证不超页高）。
- 仓库拆为双子项目：`qt/`（独立 CMake）与 `rust/`（独立 Cargo 工作区），根目录提供统一构建（`CMakeLists.txt` 开关 + `Makefile`）；字体分别复制进两子项目以保证各自独立编译；旧 Qt 代码经 git rename 归档进 `qt/`。

## 1. 桌面端“打开书 UI 冻结”

**症状**：Rust 桌面版打开 EPUB 后界面长时间无响应（忙碌遮罩不退）。

**定位**：加 `NESTREAD_TIMING=1` 计时日志后，日志停在 `start_slicing: metrics=None`，且从未出现指标到达。Slint 的 `changed` 处理器对初始布局的属性赋值不触发，而窗口一开始就是声明尺寸（1280×800），视口指标从未上报 → 分页永不启动 → busy 遮罩永久覆盖（压倒一切的主因，release/debug 都有）。

**修复**：指标改由 30ms 定时器轮询 Slint 的 `content-w/h` out 属性合成（首次见到尺寸即进入 250ms 防抖），与 Qt 版的 250ms 指标计时器等价。

**顺带优化**（同批实测）：

- debug 构建单章分页 2.9s，瓶颈是未优化的 rustybuzz 塑形；给工作区加 dev profile 包级优化（cosmic-text/rustybuzz/swash/image 等 opt-level=3），debug 分页降至 ~54ms；
- 分页 worker 预渲染首页/第二页/末页回传字节，UI 线程 `finish_slicing` 从 ~400ms 降至 ~1.4ms（release）；
- CSS 选择器编译期预解析 + 按节点 id 缓存计算样式；TextEngine 复用单个 Buffer；
- 目录侧边栏的标题页嗅探（要逐条解压读 spine）从 UI 线程移到解析线程。

## 2. Android 真机首测三连坑（PHK110 / Android 16）

手工打包 APK（aapt2/d8/zipalign/apksigner）安装后依次暴露：

1. **dlopen 失败**：`.so` 引用 `std::__ndk1::__hash_memory`，但 NDK 27/29 的 `libc++_shared.so` 都已不再导出（cdylib 允许未定义符号，构建时不报错、运行时才炸）。处理：在 app lib 内提供该符号的兼容实现（MurmurHash64A，与 libc++ 旧实现一致），符号为全 .so 唯一缺失项。
2. **布局右 2/3 被裁剪**：`.slint` 里声明的 `width:1280px` 覆盖了 Android 后端按真实密度算出的逻辑尺寸，布局按 1280 逻辑宽排版却以 density 3.5 渲染，只有左侧可见。处理：去掉 .slint 声明宽高（保留 min 尺寸），桌面初始尺寸改由 Rust `set_size`，移动端交后端布局。
3. **字体豆腐块**：fontdb 的 `load_system_fonts` 在 Android 上是空操作（无 Android 分支），且内嵌的 Droid Sans Fallback 经查实际**不含拉丁字母与数字**（只有 CJK）。处理：显式加载 `/system/fonts` 下的字体文件（NotoSansCJK TTC、Roboto、DroidSans），自定义 cosmic-text Fallback 链（含内嵌字体兜底），Slint 侧编译期 `import` 内嵌字体并设 `default-font-family`。另加首帧强制重绘（`request_redraw`），避免黑屏到首次点击。

## 3. SAF 选择器接通（选文件 / 选文件夹）

此前移动端选择器是桩（点击无反应）。接通方案：

- 新增 Java 助手类 `BookPickerActivity extends NativeActivity`（在 `rust/android/java/`，打包时 javac + d8）：提供 `launchOpenDocument`/`launchOpenTree` 静态入口，覆写 `onActivityResult` 写静态结果字段；Rust 侧在工作线程发起并轮询结果（android-activity 无 ActivityResult 通道）。
- 选文件：ContentResolver 流读入内存 → `PickedBook::Bytes` 打开。选文件夹：`ACTION_OPEN_DOCUMENT_TREE` 后用 DocumentsContract 树遍历扫描（深度/排序与桌面一致），点选条目经拷贝缓存（`files/books/`，保留最近 3 本）打开。
- 过程中修掉两个坑：`Uri.parse` 签名误写 `(CharSequence)` 致选择线程崩溃（正确签名 `(String)`）；打包脚本 find 路径模式写错导致一类 class 被漏打包（ClassNotFound 闪退），已修正并固化为 `rust/android/package-apk.sh` 一键脚本。
- 显示名问题：ColorOS 的 DocumentsProvider 对 display_name 列返回空 → 以 document_id 路径末段兜底显示名。

真机全流程验证：选 Download 文件夹 → 书库填充（含真实藏书）→ 点开书渲染正常；选单个文件 → 打开渲染正常；VIEW 冷启动亦通。

## 4. 书库切换目录时 UI 冻结（桌面，Qt 同源）

**症状**：书已打开时在书库抽屉选择新目录后界面假死。

**定位**（计时日志）：选框本身（工作线程，5.19s 为用户操作耗时）、扫描（283µs）、应用书库（71µs）都已完成，之后再无日志——是忙碌标志被永久卡住。旧版单一 busy 布尔在扫描完成路径上复刻了一条怪癖规则：仅当“从未解析过书”才清忙；书已打开时变更目录，扫描自己置的 busy 永远不清，遮罩永久覆盖。

**修复**（双端同步）：改为解析/切片/扫描三路在飞标记派生 busy，各任务完成只清自身标记；原生选择器统一放工作线程执行（避免 UI 线程内同步对话框与事件循环嵌套分发）；扫描改用 `file_type()` 快路径免逐条 stat。

**Qt 同步**：`qt/epubreader.cpp` 存在完全相同的两处怪癖清忙逻辑，已同步改为三路标记（`m_parseBusy`/`m_sliceBusy`/`m_folderBusy` + `refreshBusy()`），并把目录侧边栏构建从 `applyBook`（GUI 线程）移入解析线程（`buildTocSidebarHtmlForBook()` 随 `ParsedBook` 带回）。Qt 桌面构建与 Qt Android 真机回归（选目录扫描填充、点书打开、无假死）均通过。

## 5. About 改为 GFM 渲染

需求：About 应渲染 Markdown 文档，且支持 GitHub Flavored Markdown。

- Qt 版原本即用 QML `Text` 的 MarkdownText 渲染，无需改动。
- Rust 版原为纯文本（手写去标记）。接入 Slint `StyledText` 时发现其 `from_markdown` 对含 heading/hr/blockquote 的整文直接报错回退纯文本。方案：pulldown-cmark 以 `ENABLE_GFM`（+表格/任务列表/删除线/脚注开关）解析，再降级转换为 StyledText 子集（标题→粗体、表格→分隔行、任务列表保留 `[ ]`/`[x]`、删除线/行内代码/链接原生、图片与脚注降级为文字、裸 HTML 标签剥离），链接点击经回调打开系统浏览器。缺字符号（`− ☐ ☑ ☒ ☾ ⛶`，内嵌字体不含）替换为等价 ASCII 写法。单元测试覆盖转换与整文解析；桌面日志确认不再回退。

## 6. 系统标题栏中文方框

**症状**：桌面版 OS 窗口标题栏中书名中文显示为方框，应用内页眉正常。

**定位**：打印标题字符串码点证实字符串本身是正确的 UTF-8（`太乙金华宗旨（简体中文版）`）；X11 下标题正常；Wayland 下 GNOME/Mutter 服务端标题栏字体对该字符串无字形回退。问题在合成器标题栏渲染层，不在应用字符串本身。

**修复**（Linux 桌面）：启用客户端装饰——`no-frame` 无系统标题栏，页眉由 `WindowMoveArea` 提供拖动、自绘最小化/最大化/关闭按钮、`resize-border-width: 8px` 保留边缘缩放，中文书名只在页眉出现（已实测渲染正常）；OS 窗口标题（任务栏/概览用）在 Linux 上做消毒（非 ASCII 安全范围回退为 “NestRead”），其他平台保留完整书名。Wayland 与 X11 截图均已验证。

## 7. 验证总览

| 场景 | 结果 |
|---|---|
| Rust 单元+集成测试（含 GFM 转换、分页贴合、扫描） | ✅ 全绿 |
| 桌面 release 打开大书（分页+收尾） | ✅ ~65ms + ~1ms |
| 桌面/Wayland 截图（CSD、页眉、书库、关于入口） | ✅ |
| Android 真机（PHK110/Android 16）冷启动、VIEW 打开、SAF 选文件/文件夹、翻页、抽屉、夜间模式 | ✅ |
| Qt 桌面构建 + Android 构建与真机回归（选目录、开书） | ✅ |
| Wasm 构建/打包/启动路径 | ✅（浏览器内交互待真实浏览器复核：无头环境跑不通 winit-web 事件循环，最小示例同现） |

## 8. 遗留事项

- iOS 未验证（两实现均仅结构就绪）；
- Android：Release 签名、多 ABI、运行中二次 VIEW（onNewIntent）未处理；单文件打开为“整本读入内存再写拷贝缓存”，可后续改为流式拷贝；
- 桌面：拖放打开未接线（Rust 版）；翻页为铰链近似动画（非真 3D）；
- About 对话框的最终视觉效果以桌面端打开“关于”为准（自动化点击在本机被并发桌面操作干扰，未能留存弹窗截图；转换与解析正确性已由单元测试与运行日志证实）。

## 9. UI 仿 Foliate 改版（双实现）

**目标**：以 Foliate 的阅读体验为参照（本地代码参考 `../foliate`），在不改变阅读逻辑的前提下提升 Qt 与 Rust 两套界面的质感。

**改动**：

- 统一设计令牌：暖纸底色、墨色文字、栏色、表面色与强调色（浅/深各一套），并同步 `nestread-core` 的 `PageColors`，消除“页面光栅底色与窗口底色不一致”的双色叠层；
- 阅读区最大行宽 920px 居中（桌面页边距 40、紧凑 14），宽屏下得到书本式行长；
- 头尾栏可隐藏：中央带点按切换；桌面 5 秒空闲自动隐藏，鼠标活动/滚轮/点按/进入保留带恢复；
- 布局向 Foliate 靠拢：页眉左侧目录、居中书名、右侧夜间与菜单（书库/浏览器预览/全屏/版本/字号/关于），页脚仅 `‹` + 可拖动进度滑块 + `›`（释放时跳章）；时钟与 `Main.qml` 状态条删除；
- 目录/书库抽屉改为扁平圆角行（悬停强调色淡染、无斑马纹与行边框）；
- 弹窗统一表面色、分隔线与 10px 圆角；`ChromeButton.qml` 统一头尾栏按钮。

**关键实现点**：

- Slint 里两条栏始终保留布局高度：隐藏时只把背景换成页面色、不实例化子元素；桌面自动隐藏由既有的 30ms 轮询定时器检查 `last_chrome_activity` 完成。最初用 `visible` 直接隐藏栏位，实测会改变视口并触发重分页，因此改为“固定高度 + 隐藏内容”。
- Qt 用固定 `implicitHeight` 的 `Item` 包住 `ToolBar`，使 `Page` 的内容区在显隐时保持不变；每秒轮询 `Date.now()` 的空闲时间决定自动隐藏。
- 隐藏栏位保留区内再放一个透明 `MouseArea`/`TouchArea`，让指针移入或点击时恢复栏位（否则栏位隐藏后鼠标无处可触发）。
- 一次文本替换事故：按 `    footer: Item {` 定位时先匹配到了「关于」弹窗里的 footer，把弹窗尾部、版本弹窗和 Page 的头尾栏一并覆盖。靠大括号配平脚本与 `qmllint` 立即发现，随后按结构重建并再次 `qmllint`/运行时校验。教训：对 QML 做文本级补丁要用唯一上下文，并在每次替换后做配平检查。

**验证**：

- X11 下按窗口 id 截图取样：头尾栏 2 秒时为栏色、9 秒后为页面色（自动隐藏生效），正文区有文字像素；Wayland 下两者均无运行错误；
- `cargo test` 全绿（核心 11 + 集成 5 + 应用 1）；
- Qt 桌面构建、Qt Android 构建（Gradle 需 `JAVA_HOME` 指向 JDK 17）、Rust Android APK 打包（`rust/android/package-apk.sh`）均通过。当前无 Android 设备连接，未做真机回归。

## 10. Android 翻页冻结（cosmic-text 字体 panic）

**症状**：在 Android 上打开《赢回专注力》翻到某章后界面完全无响应；加上第一层修复后不再卡住，但应用退回空阅读页（表现为退出）。

**定位**：给 Android 诊断构建临时强制打开 `NESTREAD_TIMING`，并新增 `[nestread]` 日志（切书、分页、渲染、锁等待、每秒心跳、busy 三标记）。复现日志显示：

```
slice worker locked gen=4
thread '<unnamed>' panicked at cosmic-text .../shape.rs:275:33:
no default font found
tick busy=true flip=false page=6/8 chapter=9/24 ...
```

分页工作线程 panic 后永远不会发回 `SliceDone`，`busy_slice` 永久为 true，忙碌遮罩挡住整个界面。

**根因**：cosmic-text 的字体匹配（`Attrs::matches`）只按 style/stretch 过滤，匹配列表为空时塑形处以 `expect("no default font found")` panic。

1. 第一层：通用字体族被设为 `Noto Sans Mono`，但 Android 并未加载该族 → 等宽文本触发；
2. 第二层：字体库没有任何斜体 face（Android 只加载常规字重），书中的斜体 run 请求 `Style::Italic` → 再次触发；这次发生在 UI 线程渲染当前页时，Android 后端随后重启出空界面。

**修复**：

- 启动时把 sans/mono/serif 通用族解析为字体库中实际存在的族（带单元测试）；
- Android 额外加载等宽与斜体系统字体；没有斜体 face 时把斜体降级为常规样式；
- 解析/分页 worker 用 `catch_unwind` 包裹：panic → `SliceFailed` → 清理 busy 并弹出错误提示；UI 取引擎锁时忽略 mutex 中毒。

**验证**：PHK110 上用户复测通过（不再冻结/退出）；`cargo test` 核心 13 + 集成 5 + 应用 1 全绿；Qt 桌面与 Rust Android APK 构建通过。

**教训**：worker panic 必须总能清掉 busy；字体匹配失败可能来自 style 而不只是 family。

## 11. UI 框架再评估：能否用 GPUI 替换 Slint（2026-12-17）

**问题**：把 Slint 换成 Rust + GPUI 是否可行，以及在全平台目标下还有哪些候选。

**GPUI 结论**：只做桌面端技术上可行；要保住 Android / iOS / Wasm 则不行。

- GPUI 是 Zed 自研的 GPU UI 框架，仅覆盖桌面（macOS/Windows/Linux，Linux 后端较新），没有移动端与 Wasm 后端；而 `nestread-app` 目前同时编到桌面、Android（`backend-android-activity-06` + JNI）与 wasm32（`wasm-bindgen` / `web-sys`）。
- 成熟度：无稳定的 crates.io 版本（通常 git 依赖 Zed 仓库），破坏性 API 变更是常态，缺少正式文档、控件库与生态；IME、无障碍、剪贴板等细节都要自行兜底。
- 迁移面：`nestread-core` 与 UI 无关，完全不受影响；需要改的只有 `nestread-app`：`build.rs`、`Cargo.toml`、912 行的 `ui/app.slint`，以及 `src/app.rs` 中的 Slint 用法（ModelRc/VecModel、Timer、SharedPixelBuffer 图像、StyledText markdown、Android 集成等）。
- 若动机是性能：Slint 已走 GPU 光栅化，收益未必大；桌面端若要换，egui / iced / Dioxus 的生态比 GPUI 更稳。

**全平台候选矩阵**（D 桌面 / A Android / I iOS / W Web-Wasm）：

| 方案 | D | A | I | W | 成熟度 / 说明 |
|---|---|---|---|---|---|
| **Slint**（现状） | ✅ | ✅ | ✅ | ✅ | 原生渲染，Rust 为主、DSL 声明式；多平台是官方目标，社区小 |
| **Makepad** | ✅ | ✅ | ✅ | ✅ | 纯 Rust + 自有 DSL，全部目标都有后端；但非常年轻，文档少，IME/无障碍等坑多 |
| **egui / eframe** | ✅ | ⚠️ | ❌ | ✅ | 桌面与 wasm 很稳；Android 可经 winit 跑但非官方；iOS 基本没有；即时模式，中文 IME 与交互模型较弱 |
| **Dioxus（Blitz 渲染）** | ✅ | ⚠️ | ⚠️ | ✅ | 类 HTML/CSS；移动端仍属实验性，API 变动大 |
| **Tauri 2** | ✅ | ✅ | ✅ | — | WebView 方案：桌面/移动都支持，但“Web”本身就是网页，不存在统一的 Wasm 构建；UI 是 HTML/JS |
| **Qt/QML**（仓库内已有 `qt/`，或 CXX-Qt） | ✅ | ✅ | ✅ | ✅ | 最成熟，已被本项目实测；但 UI 是 QML，工具链为 C++/CMake，需留意 Qt 许可 |
| **Flutter + Rust 核心**（flutter_rust_bridge） | ✅ | ✅ | ✅ | ✅ | 渲染全平台成熟；但 UI 语言变为 Dart，Rust 只做核心 |
| **iced** | ✅ | ❌ | ❌ | ⚠️ | 桌面为主，移动端没有路线 |
| **Xilem / Masonry** | ✅ | ❌ | ❌ | ❌ | 实验阶段，仅桌面 |

**要点**：

- 纯 Rust + 原生渲染 + 全平台：真正的选项只有 **Slint 与 Makepad**；egui 缺 iOS，iced/Xilem 缺移动端，Dioxus 移动端仍是实验性。
- 若接受 WebView：**Tauri 2** 覆盖桌面与移动端，但不是原生渲染，也没有统一的 Wasm 目标（与第 0 节的拒绝理由一致）。
- 若接受非 Rust 的 UI 层：**Qt/QML**（项目内已有完整实现）与 **Flutter** 是成熟度最高的全平台路线，Rust 仅做核心逻辑。
- 对阅读器而言，中文 IME、文本输入与无障碍比“渲染快几毫秒”重要得多，年轻方案的隐性风险需计入。

**决定**：暂不更换，继续使用 Slint；若要验证替代方案，最值得做原型的是 **Makepad**，其次是 **Dioxus 移动端**。

## 12. Android 启动恢复阅读历史（2026-12-17）

**需求**：Android 版每次打开应用能恢复上次阅读的电子书、阅读位置与书库目录。

**现状与断点**：`Settings` 本来已有 `last_book` / `last_folder` / `positions`，启动时也会尝试恢复，但 Android 上有三处断链，实际等于每次冷启动都是默认状态：

1. **设置路径不可写**：`platform::settings_path()` 走 `dirs::config_dir()`，Android 上没有可用的配置目录，回退成相对进程 CWD 的 `.config/nestread/settings.json`，写入静默失败。
2. **SAF 授权不持久**：选择文件/文件夹后没有调用 `takePersistableUriPermission`，进程重启后 `content://` 授权失效；即使记住了目录 URI 也读不到。
3. **位置键不一致**：打开 `content://` 书时 `book_path` 实际是私有缓存副本的路径，而恢复时按原 URI 查找章节 → 永远命中不到；`last_book` 记录的也是缓存路径或显示名，可能已被缓存淘汰或根本不存在。

**修复**：

- `platform::settings_path()` 在 Android 上改用应用私有目录 `filesDir/settings.json`（经 `stash_activity` 保存的 activity 走 JNI 获取 `getFilesDir()`）；桌面/其他平台仍用系统配置目录。
- `BookPickerActivity` 在 `onActivityResult` 中对返回 URI 调用 `takePersistableUriPermission(READ)`，启动选择器时附带 `FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_PERSISTABLE_URI_PERMISSION`，使书库树与单文件授权跨重启有效。
- 统一“书籍身份” `book_key()`：`content://` 用原始 URI，其余用本地路径；位置、rendition 选择与 `last_book` 全部以它为键保存和恢复。
- 页码持久化：`Settings` 新增 `pages` 映射（旧 JSON 无此字段时 serde 默认，兼容旧设置），`remember_position` 同时记录章节与页码；翻页/分页完成时节流（1 s）写盘，切换章节立即写盘；恢复在分页完成后应用并按实际页数 clamp（字号或设备变化导致页数不同也安全）。
- Android 的「打开文件…」改为返回 SAF URI（不再只返回字节），使单文件打开与书库条目走同一条“可恢复”路径。

**验证**：`cargo test` 全绿（核心 14 + 集成 5 + 应用 1）；host、wasm32 与 aarch64-linux-android 的 `cargo check` 通过。APK 打包与 Android 真机回归待做（当前无设备连接）。

## 附：关键提交前检查

- `cargo test --manifest-path rust/Cargo.toml`（核心 + 应用测试）
- `cmake --build build/qt`（Qt 桌面）与 Qt Android 工具链构建
- `bash rust/android/package-apk.sh install`（Rust Android 打包安装）
- 根统一构建：`cmake -S . -B build -DCMAKE_PREFIX_PATH=<Qt>` 后 `cmake --build build`
