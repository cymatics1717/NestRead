**简体中文** | [English](README.en.md)

# NestRead — EPUB 阅读器

本文件是双子项目仓库中 **C++/Qt 实现**（`qt/`）的说明，可独立编译；Rust 实现见 [`../rust/README.md`](../rust/README.md)，统一构建见根目录 [`README.md`](../README.md)。共享设计见 [`../TECH_DESIGN.md`](../TECH_DESIGN.md)。

一个基于 Qt 6 Quick 的轻量 EPUB 阅读器：同一套界面适配桌面与移动端，正文不依赖浏览器内核，书籍内容不解压落盘，并自带可在浏览器中继续阅读的本地预览服务。

![浏览器预览：左侧目录栏、底部工具栏与书封面](../docs/browser-preview.png)

## 特性

- **EPUB 阅读**：支持 EPUB 2.0 / 3.0（NCX 与 nav 目录）、脚注与同章/跨章内部链接、图片和表格；一本书有多个 rendition（版本）时可选择，浏览器侧边栏也能切换；
- **流畅翻页**：章节内带 3D 翻叶动画；超长章节在后台预先切成一屏一页，只渲染当前页，单章数百页也不会卡顿或爆显存；
- **目录与书库**：应用内抽屉式目录/书库，浏览器内也有目录侧边栏和书库浮窗；自动记住每本书读到的章节、字号和深浅色；
- **桌面与移动**：窄屏自动切换为大触控按钮，边缘点击翻页、中央点击呼出工具栏；桌面支持键盘、滚轮和拖放打开；
- **浏览器预览**：应用在 `127.0.0.1` 随机端口提供本地服务，浏览器中可看目录、上下章翻页、切换字体大小、从书库直接打开另一本书；应用内切换书籍后浏览器会自动刷新；
- **轻量存储**：EPUB 只建条目索引并按需解压（64MB LRU 缓存），不向磁盘写解压副本，无需额外存储权限。

## 快速开始

要求 Qt 6.5+（需要 `Core`、`CorePrivate`、`Quick`、`Xml`、`Network`、`HttpServer`、`Concurrent`），开发验证于 Qt 6.12.1。

```bash
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build -j
./build/appnestread [path/to/book.epub]   # 命令行可直接打开一本书
```

### Android 构建

要求 Qt 的 Android kit（如 `android_arm64_v8a`）、Android SDK、NDK 与 **JDK 17**（系统默认的 Java 8 会让 Gradle 构建失败；Qt Creator kit 会自动选对 JDK，命令行构建需自己指向）。

```bash
export JAVA_HOME=/path/to/jdk-17        # 必须是 17
export ANDROID_SDK_ROOT=~/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_SDK_ROOT/ndk/29.0.13846066   # 以本机实际 NDK 版本为准

cmake -S . -B build/Android -G Ninja -DCMAKE_BUILD_TYPE=Debug \
      -DCMAKE_TOOLCHAIN_FILE=$HOME/Qt/6.12.1/android_arm64_v8a/lib/cmake/Qt6/qt.toolchain.cmake \
      -DQT_HOST_PATH=$HOME/Qt/6.12.1/gcc_64 \
      -DQT_ANDROID_ABIS=arm64-v8a \
      -DQT_USE_TARGET_ANDROID_BUILD_DIR=ON \
      -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-28 \
      -DANDROID_NDK_ROOT=$ANDROID_NDK_ROOT \
      -DCMAKE_PREFIX_PATH=$HOME/Qt/6.12.1/android_arm64_v8a
cmake --build build/Android -j
adb install -r build/Android/android-build-appnestread/build/outputs/apk/debug/android-build-appnestread-debug.apk
```

注意事项：

- Qt 工具链靠 **`ANDROID_NDK_ROOT`** 定位 NDK（传 `ANDROID_NDK` 无效，会回退到宿主机编译器并报 “not a valid android executable target”）；宿主工具可用 Qt 自带 CMake（`~/Qt/Tools/CMake/bin/cmake`）或系统 CMake，`QT_HOST_PATH` 指向桌面 kit；
- 包名固定为 `com.nestwhile.nestread`，`minSdk/targetSdk` 固定 28/36（`CMakeLists.txt` 属性），不随本机装了哪个平台版本漂移；版本号取项目版本（`0.2.0` → versionCode 200）；
- **不需要任何存储权限**：书库文件夹与单文件都经系统选择器（SAF）授权，`content://` 书籍在后台一次性拷贝到应用私有 `files/books/` 缓存（保留最近 3 本）后按本地文件阅读；文件管理器中选中 `.epub` 可用「打开方式」调起本应用（同时匹配 `application/epub+zip` 与 `.epub` 后缀的 octet-stream）；
- Release 签名未在仓库内配置（本地发布时用 `QT_ANDROID_SIGN_APK`、`QT_ANDROID_KEYSTORE_PATH`、`QT_ANDROID_KEY_ALIAS` 等目标属性设置，见 Qt 文档）；
- 已在真实设备（Android 16、arm64）验证：全屏启动、选文件夹扫出 Download 全部书籍、单文件打开、打开方式、点按翻页/呼出工具栏、字号调节、深色模式、返回键分层关闭；详见技术设计文档的平台说明与验证记录。

### WebAssembly 构建

使用 Qt 的 `wasm_multithread`（或 singlethread）kit 并设置 `EMSDK` 环境变量指向 Emscripten 后照常配置 CMake 即可；`CMakeLists.txt` 会为 Emscripten 目标启用 Asyncify 并打包内置中文字体（`fonts/`，因 Wasm 运行时没有系统字体、默认仅有 DejaVu 而中文会显示为方框）。

注意事项：

- **部署响应头**：`wasm_multithread` kit 需要同源隔离，静态服务器必须返回 `Cross-Origin-Opener-Policy: same-origin` 与 `Cross-Origin-Embedder-Policy: require-corp`，否则页面停在 Loading；singlethread kit 无此要求；
- **打开书籍**：通过文件选择对话框或拖放 `.epub` 到画布（文件以 `weblocalfile:` Blob 形式提供）；整本书会一次性读入内存、解析与分页在主线程同步执行（大章节时界面可能短暂无响应）；
- **浏览器预览不可用**：浏览器页面不能监听 TCP 端口，本地 HTTP 预览服务在 Wasm 上自动禁用，菜单中的「浏览器预览」不可用；
- **编码**：UTF-8/UTF-16 与 GBK、Big5（简/繁）章节按声明解码；Shift-JIS/EUC-JP/EUC-KR 尚未解码。

## 使用方式

- **打开书**：拖放 `.epub` 文件到窗口、点「书库 → 打开文件」、在书库抽屉里点选，或从命令行传入路径；
- **书库**：在应用内选一个文件夹扫描其中的 `.epub`（含子目录），之后可随时切换；
- **浏览器预览**：从页眉「菜单 → 浏览器预览」在浏览器打开，点击页面上的「☰ 目录」看目录，底部按钮可翻章、开书库、调字体。

快捷键：

| 按键 | 功能 |
|---|---|
| ← / ↑ / PgUp | 上一页 |
| → / ↓ / PgDn / Space | 下一页 |
| Home / End | 首章 / 末章 |
| C / B / O | 目录 / 书库 / 打开文件 |
| + / − | 字号增 / 减 |
| F | 全屏 |
| Q | 退出 |

## 项目结构

| 路径 | 说明 |
|---|---|
| `main.cpp` | 启动入口：应用信息、QML 引擎、浏览器图片网络拦截 |
| `epubreader.hpp/.cpp` | 阅读器后端：EPUB 解析、懒解压虚拟层、分页切片、书库扫描、本地 HTTP 服务 |
| `qml/Main.qml` | 窗口与页面栈 |
| `qml/EPage.qml` | 阅读界面：正文、3D 翻页、目录/书库抽屉、对话框与设置 |
| `qml/ETreeView.qml` | 目录/书库树列表 |
| `../docs/browser-preview.png` | 浏览器预览截图 |
| [`TECH_DESIGN.md`](TECH_DESIGN.md) | 完整技术设计：架构、数据流、关键取舍与验证记录 |
| [`CHANGES.md`](../CHANGES.md) | 版本变更与关于页面内容 |

## 文档

详细设计、并发模型、内存预算与已知限制见 [`TECH_DESIGN.md`](TECH_DESIGN.md)。
