**简体中文** | [English](README.en.md)

# og — EPUB 阅读器（Rust + Slint 版，`rust/` 子项目）

一个基于 Rust + Slint 的轻量 EPUB 阅读器：同一套界面适配桌面与移动端，正文由自研排版分页器渲染（不依赖浏览器内核），书籍内容不解压落盘，并自带可在浏览器中继续阅读的本地预览服务。本文件是双子项目仓库中 **Rust 实现**（`rust/`）的说明，可独立编译；C++/Qt 实现见 [`../qt/README.md`](../qt/README.md)，统一构建见根目录 [`README.md`](../README.md)，共享行为规格见 [`../TECH_DESIGN.md`](../TECH_DESIGN.md)。

## 特性

- **EPUB 阅读**：支持 EPUB 2.0 / 3.0（NCX 与 nav 目录）、脚注与同章/跨章内部链接、图片和表格；一本书有多个 rendition（版本）时可选择，浏览器侧边栏也能切换；
- **自研分页**：章节经 DOM 块级展平后用 cosmic-text 按真实排版逐行装页，只渲染当前一屏，单章数百页也不会卡顿或爆显存；改字号/旋转/缩放窗口自动重分页并保持位置；
- **目录与书库**：应用内抽屉式目录/书库，浏览器内也有目录侧边栏和书库浮窗；自动记住每本书读到的章节与页码、字号和深浅色，重开应用后恢复上次的书、阅读位置与书库目录（桌面设置位于系统配置目录 `nestread/settings.json`，Android 位于应用私有目录 `files/settings.json`）；
- **桌面与移动**：窄屏自动切换为大触控按钮，边缘点击翻页、中央点击呼出工具栏、水平滑动翻页；桌面支持键盘与滚轮；
- **浏览器预览**：应用在 `127.0.0.1` 随机端口提供本地服务，浏览器中可看目录、上下章翻页、切换字体大小、从书库直接打开另一本书；应用内切换书籍后浏览器会自动刷新；
- **轻量存储**：EPUB 只建条目索引并按需解压（64MB LRU 缓存），不向磁盘写解压副本；
- **编码**：按声明以 `encoding_rs` 解码 UTF-8/16、GBK、Big5、Shift-JIS、EUC-JP/KR、windows-1252 等（日/韩文遗留编码章节亦可读）。

## 快速开始（桌面）

要求 Rust（rustup）与系统图形库（Linux 需 X11/Wayland 开发库与 OpenGL；字体由 cosmic-text 的 fontdb 加载系统字体）：

```bash
cd rust
cargo build --release
./target/release/nestread [path/to/book.epub]   # 命令行可直接打开一本书
# 也可以在仓库根执行 cargo build --release --manifest-path rust/Cargo.toml（产物在 rust/target/release/）
```

## Android 构建

Rust 侧已在真机（PHK110 / Android 16）验证：`aarch64-linux-android` 的 cdylib（导出 `android_main`）经 aapt2/d8/apksigner 手工打包安装后，冷启动、「打开方式」VIEW 打开、翻页、目录/书库抽屉、夜间模式均正常。APK 组装需把 cdylib 作为 `lib/arm64-v8a/libnestread_app.so`、Slint 后端生成的 Java 类（`target/aarch64-linux-android/release/build/i-slint-backend-android-activity-*/out/java` 下的 `.class`）经 d8 转 `classes.dex`，与 [`android/AndroidManifest.xml`](android/AndroidManifest.xml) 资源（包名 `com.nestwhile.nestread`、minSdk 28、仅 INTERNET 权限、EPUB「打开方式」过滤器）一同打包签名。

```bash
rustup target add aarch64-linux-android
export JAVA_HOME=/path/to/jdk-17            # Slint 的 Android 后端构建脚本需 javac
export ANDROID_HOME=~/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_HOME/ndk/<version>
export TOOLCHAIN=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin
export CC_aarch64_linux_android=$TOOLCHAIN/aarch64-linux-android28-clang
export CXX_aarch64_linux_android=$TOOLCHAIN/aarch64-linux-android28-clang++
export AR_aarch64_linux_android=$TOOLCHAIN/llvm-ar
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$TOOLCHAIN/aarch64-linux-android28-clang
cargo build --manifest-path rust/Cargo.toml --target aarch64-linux-android -p nestread-app --lib
# => rust/target/aarch64-linux-android/debug/libnestread_app.so (含 android_main 导出)
```

注意：Android 的 SAF 文件/文件夹选择器已接通（「打开文件…」经系统文档选择器打开；「选择文件夹…」经 DocumentsContract 树扫描填充书库，点选条目经拷贝缓存打开）；选择结果申请持久化 URI 授权，因此下次启动能恢复上次的书、阅读位置与书库目录。VIEW 冷启动同样经 ContentResolver 读入。安全区让距走 Slint 后端的真实窗口 insets。字体：Android 上显式加载 `/system/fonts` 下的系统字体文件，并内嵌 Droid Sans Fallback 兜底（fontdb 的 `load_system_fonts` 在 Android 为空操作）。APK 打包脚本见 `android/package-apk.sh`。


### Android 测试

前置：手机开启 USB 调试，`adb devices` 显示设备；SDK/NDK 与 JDK 17 就绪。

```bash
# 构建 + 安装（release cdylib → aapt2/d8/apksigner → adb install -r）
bash rust/android/package-apk.sh install
# 只构建：打印签名 APK 路径
bash rust/android/package-apk.sh
```

```bash
# 启动应用
adb shell monkey -p com.nestwhile.nestread -c android.intent.category.LAUNCHER 1
# 崩溃 / panic 日志
adb logcat -s AndroidRuntime:E RustStdoutStderr:V
# 或按关键词过滤
adb logcat | grep -iE "nestread|slint|panic|AndroidRuntime"
```

准备测试书并打开：

```bash
adb push /tmp/big1.epub /sdcard/Download/
```

应用内走「菜单 → 书库 → 打开文件…」，选择 Download 中的 EPUB。也可在给 URI 读授权后测试 VIEW 冷启动：

```bash
adb shell am start -n com.nestwhile.nestread/.BookPickerActivity \
  -a android.intent.action.VIEW \
  -d "content://com.android.externalstorage.documents/document/primary%3ADownload%2Fbig1.epub" \
  -t application/epub+zip -g
```

`file:///sdcard/...` 在分区存储下通常读不到，优先用 `content://` 或应用内选择器。

回归清单：冷启动、打开书、翻页/滑动、中央点按隐藏工具栏、目录/书库抽屉、文件夹扫描、夜间模式、旋转屏幕、返回键分层关闭、字号 A−/A+。

注意：Rust APK 的 `versionCode=30000`，Qt APK 为 `200`；从 Rust 版换装 Qt 版需先 `adb uninstall com.nestwhile.nestread`（`adb install -r` 会报版本降级）。

## WebAssembly 构建

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli   # 版本需与 wasm-bindgen crate 对应
cargo build --manifest-path rust/Cargo.toml --target wasm32-unknown-unknown -p nestread-app --lib
wasm-bindgen --target web --out-dir rust/web rust/target/wasm32-unknown-unknown/debug/nestread_app.wasm
python3 -m http.server 8931 --directory rust/web   # 打开 http://127.0.0.1:8931/
```

Wasm 注意事项：浏览器页面不能监听 TCP 端口，本地 HTTP 预览自动禁用；通过文件选择打开书籍（整本读入内存）；分页在主线程同步执行（大章节可能短暂阻塞）；内置 Droid Sans Fallback 中文字体（`rust/fonts/`，已随子项目自带）；解析/切片不使用工作线程。构建与启动路径已验证（见 TECH_DESIGN 的 Rust 部分），但无头环境无法运行 winit-web 事件循环，浏览器内的实际交互验证待真实浏览器复核。

## 使用方式

- **打开书**：点「书库 → 打开文件…」、在书库抽屉里点选，或从命令行传入路径；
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
| `crates/nestread-core` | 平台无关核心：EPUB 解析（container/OPF/NCX/nav）、懒解压 ZIP 层 + LRU、遗留编码解码、分页排版、页面光栅化、HTTP 预览逻辑、书库扫描、设置 |
| `crates/nestread-app` | Slint 界面与状态机（`ui/app.slint`、`src/app.rs`）、本地预览服务器（`src/http.rs`）、平台胶水（`src/platform.rs`） |
| `web/index.html` | Wasm 宿主页面 |
| `android/` | Rust 版 Android 清单与图标 |
| `../qt/` | C++/Qt 6 实现子项目（独立编译，见其 README） |
| [`TECH_DESIGN.md`](TECH_DESIGN.md)（本目录） | Rust 实现设计：架构、分页/渲染、状态机、平台与验证记录 |
| [`../TECH_DESIGN.md`](../TECH_DESIGN.md) | 双实现共享的行为规格与验收基线 |
| [`CHANGES.md`](../CHANGES.md) | 版本变更 |

## 已知差距（相对旧 Qt 版）

- 翻页动画为铰链收缩+阴影的近似（保留 500ms 与立即切换语义），非真 3D 翻叶；桌面拖放打开未接入（winit drop 事件未接线），可用对话框/命令行替代；
- Android：选择器均已接通（SAF 文件/文件夹、VIEW 冷启动）；Release 签名未配置，运行中二次 VIEW（`onNewIntent`）未处理；
- iOS：仅结构就绪（lib/入口齐备），未在本机验证构建；
- WebAssembly：文件夹选择不可用（仅单文件）；分页主线程同步；
- 排版子集：无 flex/grid、ruby、SVG/MathML 渲染（与旧版相同限制）；下划线仅链接绘制；外部 CSS 仅支持常见选择器与基础声明；
- 窗口初始尺寸固定 1280×800（旧版为屏幕宽高 80%×85%）；设置不迁移旧 QSettings 数据；
- ZIP 仅支持 store/deflate 压缩（如旧版 QZipReader）；GBK/Big5 对未映射字节的容错策略为 encoding_rs 的 WHATWG resync（与旧手写映射表在坏字节上可能有差异），但新增 Shift-JIS/EUC-JP/EUC-KR 支持。

## 文档

详细设计见本目录 [`TECH_DESIGN.md`](TECH_DESIGN.md)（Rust 实现）与根目录 [`../TECH_DESIGN.md`](../TECH_DESIGN.md)（共享规格）；Qt 实现的设计见 [`../qt/TECH_DESIGN.md`](../qt/TECH_DESIGN.md)。
