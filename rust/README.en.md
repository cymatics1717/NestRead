[简体中文](README.md) | **English**

# NestRead — EPUB reader (Rust + Slint, `rust/` subproject)

A lightweight EPUB reader in Rust + Slint: one UI for desktop and mobile, body text laid out by a custom paginator (no browser engine), book contents never extracted to disk, plus a built-in local browser-preview server. This file documents the **Rust implementation** (`rust/`) of the dual-subproject repository and builds independently; see [`../qt/README.en.md`](../qt/README.en.md) for the C++/Qt implementation, the root [`README.en.md`](../README.en.md) for unified builds, and [`../TECH_DESIGN.en.md`](../TECH_DESIGN.en.md) for the shared behavioural spec.

## Features

- **EPUB reading**: EPUB 2.0 / 3.0 (NCX and nav TOCs), footnotes and internal links, images and tables; multi-rendition books can switch versions both in-app and in the browser sidebar;
- **Custom pagination**: chapters are flattened from the DOM and packed line-by-line with cosmic-text measurement at the real viewport size; only the current screen is rendered, so hundred-page chapters stay smooth; resizing / font changes re-paginate in place;
- **TOC and library**: drawer TOC/library in-app, sidebar and library panel in the browser; per-book chapter and page, font size and theme are remembered, and the last book, reading position and library folder are restored on relaunch (`nestread/settings.json` in the platform config dir on desktop, `files/settings.json` in the app-private dir on Android);
- **Desktop and mobile**: narrow screens switch to large touch targets, edge-tap and swipe paging, centre-tap toolbar; desktop keyboard and wheel support;
- **Browser preview**: serves on `127.0.0.1` at an ephemeral port with TOC sidebar, prev/next chapter, font scaling and library switching; switching books in-app auto-refreshes the browser;
- **Lightweight storage**: entry index + on-demand decompression (64 MiB LRU caches), nothing extracted to disk;
- **Encodings**: UTF-8/16, GBK, Big5, Shift-JIS, EUC-JP/KR and windows-1252 via `encoding_rs`.

## Quick start (desktop)

Requires Rust (rustup) and system graphics libraries (X11/Wayland dev libs + OpenGL on Linux; fonts come from the system via fontdb):

```bash
cd rust
cargo build --release
./target/release/nestread [path/to/book.epub]
# Or from the repository root: cargo build --release --manifest-path rust/Cargo.toml (artifact in rust/target/release/)
```

## Android

The Android build is verified on a real device (PHK110 / Android 16): the cdylib (exporting `android_main`) is packaged manually with aapt2/d8/apksigner — bundle it as `lib/arm64-v8a/libnestread_app.so`, dex the Slint backend's generated Java classes, and use [`android/`](android/) (package `com.nestwhile.nestread`, minSdk 28, INTERNET only, EPUB "Open with" filters). Cold start, VIEW-intent open, SAF file/folder pickers (library scan via DocumentsContract), page turns, drawers and dark mode all work on device. Picker results take a persistable URI grant, so the last book, reading position and library folder are restored on the next launch. Needs JDK 17 (`javac` for the Slint Android backend build script) and the NDK clang as linker — see the Chinese README for the exact environment snippet.


### Android testing

With USB debugging enabled and the device visible in `adb devices` (SDK/NDK and JDK 17 ready):

```bash
bash rust/android/package-apk.sh install   # build + adb install -r
bash rust/android/package-apk.sh           # build only; prints the signed APK path
adb shell monkey -p com.nestwhile.nestread -c android.intent.category.LAUNCHER 1
adb logcat -s AndroidRuntime:E RustStdoutStderr:V   # crashes / panics
```

Push a test book and open it via “Menu → Library → Open file…”, or test a cold VIEW intent (URI read grant included):

```bash
adb push /tmp/big1.epub /sdcard/Download/
adb shell am start -n com.nestwhile.nestread/.BookPickerActivity \
  -a android.intent.action.VIEW \
  -d "content://com.android.externalstorage.documents/document/primary%3ADownload%2Fbig1.epub" \
  -t application/epub+zip -g
```

`file:///sdcard/...` is normally unreadable under scoped storage; prefer `content://` or the in-app picker.

Regression checklist: cold start, open book, page turn/swipe, centre-tap chrome toggle, TOC/library drawers, folder scan, dark mode, rotation, layered Back handling, A−/A+ font size.

Note: the Rust APK uses `versionCode=30000` while the Qt APK uses `200`; switching from Rust back to Qt requires `adb uninstall com.nestwhile.nestread` (`adb install -r` reports a version downgrade).

## WebAssembly

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli
cargo build --manifest-path rust/Cargo.toml --target wasm32-unknown-unknown -p nestread-app --lib
wasm-bindgen --target web --out-dir rust/web rust/target/wasm32-unknown-unknown/debug/nestread_app.wasm
python3 -m http.server 8931 --directory rust/web   # http://127.0.0.1:8931/
```

No TCP listening in the browser (preview server disabled), books are read into memory via the file picker, pagination runs synchronously on the main thread, and a bundled CJK fallback font is compiled in.

## Project structure

| Path | What |
|---|---|
| `crates/nestread-core` | Platform-independent core: EPUB parsing, lazy zip layer + LRU, legacy decoding, pagination, page rasterisation, HTTP preview logic, library scan, settings |
| `crates/nestread-app` | Slint UI + state machine (`ui/app.slint`, `src/app.rs`), preview server (`src/http.rs`), platform glue (`src/platform.rs`) |
| `web/index.html` | Wasm host page |
| `android/` | Android manifest and icons for the Rust build |
| `../qt/` | C++/Qt 6 implementation subproject (see its README) |

Usage, shortcuts, build notes and known gaps (page-flip approximation, Android SAF pickers wired; warm VIEW intents pending, iOS unverified, drag-and-drop not wired) are documented in the Chinese README and [`TECH_DESIGN.en.md`](TECH_DESIGN.en.md) in this directory; the shared spec is the root [`../TECH_DESIGN.en.md`](../TECH_DESIGN.en.md).
