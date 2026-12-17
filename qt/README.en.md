[简体中文](README.md) | **English**

# NestRead — EPUB Reader

This file documents the **C++/Qt implementation** (`qt/`) of the dual-subproject repository; it builds independently. For the Rust implementation see [`../rust/README.md`](../rust/README.md), for unified builds see the root [`README.md`](../README.md), and for the shared design see [`../TECH_DESIGN.md`](../TECH_DESIGN.md).

A lightweight EPUB reader built on Qt 6 Quick: one UI for desktop and mobile, body text rendered without a browser engine, book contents never extracted to disk, and a built-in local preview server so you can keep reading in a browser.

![Browser preview: table-of-contents sidebar, bottom toolbar and book cover](../docs/browser-preview.png)

## Features

- **EPUB reading**: EPUB 2.0 / 3.0 (NCX and nav TOCs), footnotes and same-/cross-chapter internal links, images and tables; multi-rendition books can switch versions in-app and in the browser sidebar;
- **Smooth paging**: 3D leaf-flip animation within a chapter; overlong chapters are pre-sliced into one screen per page in the background and only the current page is rendered, so hundred-page chapters neither jank nor blow up GPU memory;
- **TOC & library**: drawer-style table of contents and library in-app, plus a TOC sidebar and library panel in the browser; reading position, font size and dark mode are remembered per book;
- **Desktop & mobile**: narrow screens switch to large touch targets, edge taps turn pages and a center tap toggles the toolbars; desktop supports keyboard, wheel and drag-and-drop opening;
- **Browser preview**: the app serves a local preview on a random `127.0.0.1` port — browse the TOC, turn chapters, resize fonts and open another book from the library; the browser page auto-refreshes when you switch books in the app;
- **Lightweight storage**: EPUBs are only indexed and decompressed on demand (64 MB LRU caches), nothing is written to disk, and no extra storage permission is needed.

## Quick start

Requires Qt 6.5+ (`Core`, `CorePrivate`, `Quick`, `Xml`, `Network`, `HttpServer`, `Concurrent`); developed and verified on Qt 6.12.1.

```bash
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_PREFIX_PATH=/path/to/Qt/6.12.1/gcc_64
cmake --build build -j
./build/appnestread [path/to/book.epub]   # or pass a book path on the command line
```

### Android build

Requires a Qt for Android kit (e.g. `android_arm64_v8a`), the Android SDK, an NDK and **JDK 17** (the system-default Java 8 breaks the Gradle build; Qt Creator kits select the right JDK automatically, CLI builds must point at it themselves).

```bash
export JAVA_HOME=/path/to/jdk-17        # must be 17
export ANDROID_SDK_ROOT=~/Android/Sdk
export ANDROID_NDK_ROOT=$ANDROID_SDK_ROOT/ndk/29.0.13846066   # use your local NDK version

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

Notes:

- The Qt toolchain locates the NDK via **`ANDROID_NDK_ROOT`** (passing `ANDROID_NDK` is ineffective: it falls back to the host compiler and fails with “not a valid android executable target”); host tools can come from Qt's bundled CMake (`~/Qt/Tools/CMake/bin/cmake`) or a system CMake, with `QT_HOST_PATH` pointing at the desktop kit;
- The package name is pinned to `com.nestwhile.nestread` and `minSdk/targetSdk` to 28/36 via `CMakeLists.txt` properties, so they do not drift with whichever platforms happen to be installed; the version comes from the project version (`0.2.0` → versionCode 200);
- **No storage permission is needed**: library folders and single files go through the system picker (SAF grants); `content://` books are copied once in the background into the app-private `files/books/` cache (most recent 3 kept) and then read as local files; selecting an `.epub` in a file manager offers this app under “Open with” (matching both `application/epub+zip` and octet-stream `.epub` suffixes);
- Release signing is not configured in the repo (for local releases set target properties such as `QT_ANDROID_SIGN_APK`, `QT_ANDROID_KEYSTORE_PATH`, `QT_ANDROID_KEY_ALIAS`; see the Qt docs);
- Verified on a real device (Android 16, arm64): fullscreen launch, folder scan of a whole Download folder, single-file opening, Open-with, tap paging / toolbar toggle, font resizing, dark mode, layered Back behavior; see the platform notes and verification record in the technical design doc.

### WebAssembly build

Configure with Qt's `wasm_multithread` (or singlethread) kit and `EMSDK` pointing at Emscripten; `CMakeLists.txt` enables Asyncify for Emscripten targets and bundles a CJK fallback font (`fonts/` — the Wasm runtime has no system fonts and ships only DejaVu, so Chinese would render as tofu boxes).

Notes:

- **Deployment headers**: the `wasm_multithread` kit needs cross-origin isolation — the static server must send `Cross-Origin-Opener-Policy: same-origin` and `Cross-Origin-Embedder-Policy: require-corp`, or the page hangs at Loading; the singlethread kit has no such requirement;
- **Opening books**: via the file picker or by dropping an `.epub` onto the canvas (files arrive as `weblocalfile:` blobs); the whole book is read into memory once and parsing/pagination run synchronously on the main thread (the UI may briefly stall on huge chapters);
- **No browser preview**: browsers cannot listen on TCP ports, so the local HTTP preview server is disabled on Wasm and the “Browser Preview” menu entry is unavailable;
- **Encodings**: UTF-8/UTF-16 and GBK/Big5 (Simplified/Traditional) chapters are decoded per their declarations; Shift-JIS/EUC-JP/EUC-KR are not decoded yet.

## Usage

- **Open a book**: drop an `.epub` onto the window, use “Library → Open file”, pick from the library drawer, or pass a path on the command line;
- **Library**: choose a folder in-app to scan it (recursively) for `.epub` files and switch between them any time;
- **Browser preview**: use “Menu → Browser Preview” in the header to open it in a browser, use “☰ Contents” for the TOC, and the bottom buttons to turn chapters, open the library and resize fonts.

Shortcuts:

| Key | Action |
|---|---|
| ← / ↑ / PgUp | Previous page |
| → / ↓ / PgDn / Space | Next page |
| Home / End | First / last chapter |
| C / B / O | Contents / Library / Open file |
| + / − | Font size + / − |
| F | Full screen |
| Q | Quit |

## Project structure

| Path | Description |
|---|---|
| `main.cpp` | Entry point: app info, QML engine, browser-image network interception |
| `epubreader.hpp/.cpp` | Reader backend: EPUB parsing, lazy-decompression virtual layer, pagination slicing, library scan, local HTTP service |
| `qml/Main.qml` | Window and page stack |
| `qml/EPage.qml` | Reading UI: body text, 3D paging, TOC/library drawers, dialogs and settings |
| `qml/ETreeView.qml` | TOC/library tree list |
| `../docs/browser-preview.png` | Browser preview screenshot |
| [`TECH_DESIGN.en.md`](TECH_DESIGN.en.md) | Full technical design: architecture, data flow, key trade-offs and verification records |
| [`CHANGES.en.md`](../CHANGES.en.md) | Version changes and About-page content |

## Documentation

Detailed design, concurrency model, memory budgets and known limitations: see [`TECH_DESIGN.en.md`](TECH_DESIGN.en.md).
