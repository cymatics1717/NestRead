**简体中文** | [English](README.en.md)

# NestRead — EPUB 阅读器（双实现仓库）

一个轻量 EPUB 阅读器，同一套界面与行为适配桌面与移动端：正文不依赖浏览器内核，书籍内容不解压落盘，并自带可在浏览器中继续阅读的本地预览服务。仓库内含**两个独立实现**，行为规格共享（[根共享设计](TECH_DESIGN.md)）:

| 子项目 | 技术栈 | 状态 | 说明 |
|---|---|---|---|
| [`qt/`](qt/README.md) | C++17 + Qt 6.5+（QML 界面） | 成熟版 0.2.0，Android/Wasm 已实测 | `QTextDocument` 测量分页 + RichText 渲染 |
| [`rust/`](rust/README.md) | Rust + Slint 1.19 | 0.3.0 新重写，桌面与 Android 真机已验证 | cosmic-text 行级分页 + 光栅化渲染（无 `CorePrivate` 依赖） |

![浏览器预览：左侧目录栏、底部工具栏与书封面](docs/browser-preview.png)

## 共性特性（两实现一致）

- **EPUB 阅读**：EPUB 2.0 / 3.0（NCX 与 nav 目录）、脚注与同章/跨章内部链接、图片和表格；多 rendition 书籍可选择，浏览器侧边栏也能切换；
- **分页**：超长章节按真实视口预先分页，只渲染当前一屏，单章数百页不卡顿；改字号/旋转/缩放自动重分页保持位置；
- **浏览器预览**：`127.0.0.1` 随机端口本地服务——目录侧边栏、上下章、字号缩放、书库浮窗换书、应用内切书自动刷新；
- **轻量存储**：条目索引 + 按需解压（64MiB LRU），无解压落盘、无额外存储权限；
- **持久化**：记住每本书的章节（Rust 版另含页码）、字号、深浅色与 rendition 选择；编码按声明解码（Rust 版另支持 Shift-JIS/EUC 日韩遗留编码）。

左侧子项目 README 有各自的使用说明、快捷键与平台注意事项（Rust 版已知差距：翻页动画近似、iOS 未验证、桌面拖放未接线等，见其 README）。详细开发过程见 [`docs/PROCESS.md`](docs/PROCESS.md)。

## 构建

### 独立构建（各自独立）

```bash
# Qt/C++（在 qt/ 目录内，或从根以 -S qt）
cmake -S qt -B build/qt -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build/qt -j
./build/qt/appnestread [path/to/book.epub]

# Rust/Slint（工作区根在 rust/）
cargo build --release --manifest-path rust/Cargo.toml
./rust/target/release/nestread [path/to/book.epub]
```

### 统一构建（根 CMake / Make）

```bash
# 根 CMake：Qt 走子目录构建，Rust 走 Cargo 自定义目标；任一侧可关
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64 \
      -DNESTREAD_BUILD_QT=ON -DNESTREAD_BUILD_RUST=ON
cmake --build build -j
# 只建一侧：-DNESTREAD_BUILD_QT=OFF（免 Qt）或 -DNESTREAD_BUILD_RUST=OFF（免 cargo）

# 或用快捷入口（默认 Qt 前缀 ~/Qt/6.12.1/gcc_64，QT_PREFIX= 可覆盖）
make all        # 依次独立构建两实现
make qt         # 仅 Qt（build/qt）
make rust       # 仅 Rust（rust/target）
make test       # Rust 核心测试
```

Qt Creator 可直接“打开项目”根目录的 `CMakeLists.txt`：`appnestread` 作为运行目标出现在子目录 `qt/` 下，Rust 目标随构建配置选择 cargo profile（Debug → `dev`，其余 → `release`）。IDE 启动的进程可能不继承 shell 的 `PATH`，根工程额外在 `~/.cargo/bin` 查找 cargo；仍找不到时只发出警告并跳过 Rust 目标，Qt 侧照常可编译（而不是让整个工程配置失败）。

两实现各自的 Android / WebAssembly 构建步骤见子项目 README（`qt/README.md`、`rust/README.md`）。

## 仓库结构

| 路径 | 说明 |
|---|---|
| `qt/` | C++/Qt 子项目：完整源码、QML、Android 模板、字体、独立 CMake 构建 |
| `rust/` | Rust 子项目：Cargo 工作区（`crates/nestread-core` 核心 + `crates/nestread-app` Slint 界面）、Web/ Android 清单、字体 |
| `CMakeLists.txt` / `Makefile` | 根统一构建入口（`NESTREAD_BUILD_QT` / `NESTREAD_BUILD_RUST` 开关） |
| [`TECH_DESIGN.md`](TECH_DESIGN.md) | 共享技术设计：行为规格、数据模型、预览协议、验收基线 |
| `qt/TECH_DESIGN.md` / `rust/TECH_DESIGN.md` | 各实现内部设计（双语） |
| [`CHANGES.md`](CHANGES.md) | 双实现共享变更日志（条目标注所属实现） |
| `docs/` | 共享截图素材 |

## 文档

- 共享规格：[`TECH_DESIGN.md`](TECH_DESIGN.md)（行为、协议、验收基线）
- Qt 实现：[`qt/README.md`](qt/README.md) · [`qt/TECH_DESIGN.md`](qt/TECH_DESIGN.md)
- Rust 实现：[`rust/README.md`](rust/README.md) · [`rust/TECH_DESIGN.md`](rust/TECH_DESIGN.md)
- 变更历史：[`CHANGES.md`](CHANGES.md)
- 开发过程记录：[`docs/PROCESS.md`](docs/PROCESS.md)（2026-12-16 重写与双端同步的详细问题定位与修复过程）
