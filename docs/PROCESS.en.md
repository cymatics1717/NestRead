**简体中文** | [English](PROCESS.en.md)

# Development Process Log: the Rust Rewrite and Dual-Implementation Sync (2026-12-16)

This note records how the project went from a single Qt implementation to the `qt/` + `rust/` dual-subproject layout, and the sequence of on-device/desktop issues found and fixed afterwards. The behavioural spec lives in [`../TECH_DESIGN.en.md`](../TECH_DESIGN.en.md); per-implementation details are in [`../qt/TECH_DESIGN.en.md`](../qt/TECH_DESIGN.en.md) and [`../rust/TECH_DESIGN.en.md`](../rust/TECH_DESIGN.en.md); version entries are in [`../CHANGES.en.md`](../CHANGES.en.md).

## 0. Starting point and overall route

The question was whether the reader could move to Rust while keeping full multi-platform support. Decisions:

- UI toolkit: **Slint** (declarative; native desktop/Android/iOS/Wasm coverage). Rejected: egui (weak interaction model), Tauri (WebView route, no Wasm target).
- Body rendering: custom — cosmic-text shaping for measurement, line-greedy pagination, rasterised pages (measure and paint share one engine, so page heights fit by construction).
- Repository split into two independently buildable subprojects (`qt/` CMake, `rust/` Cargo workspace) with a root unified build (CMake switches + Makefile). Fonts are copied into each subproject so neither depends on the other; the old Qt code moved under `qt/` via git rename.

## 1. Desktop freeze when opening a book

**Symptom**: the Rust desktop build hung on the busy overlay after opening an EPUB.

**Diagnosis** (via `NESTREAD_TIMING=1` logs): pagination never started because viewport metrics were never reported — Slint `changed` handlers don't fire for the initial layout pass, and the window starts at its declared size, so no change ever occurred. The busy overlay therefore never cleared.

**Fix**: metrics are synthesised by the 30 ms poll timer reading Slint's `content-w/h` out properties (250 ms debounce, like the old QML timer).

**Same-batch optimisations** (measured): dev-profile package opt-levels for the shaping stack (debug pagination 2.9 s → ~54 ms); worker pre-render of first/second/last pages; CSS selectors pre-parsed with per-node style caching; one reused shaping buffer; TOC-sidebar construction moved to the parse thread.

## 2. Android first-device-test triple fault (PHK110 / Android 16)

Manual APK packaging (aapt2/d8/zipalign/apksigner) surfaced three issues in sequence:

1. **dlopen failure**: the `.so` references `std::__ndk1::__hash_memory`, which NDK 27/29 `libc++_shared.so` no longer exports (cdylib links tolerate undefined symbols, so this only fails at load). Fixed with a small compatibility shim in the app lib (MurmurHash64A, matching libc++'s legacy implementation) — it was the only missing symbol.
2. **Layout clipping**: the `.slint` `width: 1280px` declaration overrode the Android backend's density-derived logical size, so only the left third landed on screen. Fixed by removing declared width/height from `.slint` (desktop initial size is now set from Rust; mobile fills the screen via the backend).
3. **Tofu glyphs**: fontdb's `load_system_fonts` is a no-op on Android, and the embedded Droid Sans Fallback contains no Latin/digits at all. Fixed by explicitly loading `/system/fonts` files, a custom cosmic-text fallback chain, a compile-time embedded-font import for Slint UI text, and a first-frame `request_redraw`.

## 3. Wiring the SAF pickers (document + folder)

The mobile pickers were stubs (taps did nothing). Now:

- A tiny Java activity (`BookPickerActivity extends NativeActivity`, in `rust/android/java/`) launches `ACTION_OPEN_DOCUMENT` / `ACTION_OPEN_DOCUMENT_TREE` and records results in static fields — android-activity has no activity-result channel, so the Rust worker thread that runs the picker polls those fields over JNI.
- File picks are read into memory via ContentResolver; folder picks are scanned through DocumentsContract (same depth/sort rules as desktop), and tapping an entry copies the book into the private `files/books/` cache (3 kept) before opening. Cold-start VIEW intents reuse the same read path.
- Two bugs were found and fixed by device testing: `Uri.parse` called with a `(CharSequence)` signature that doesn't exist (thread crash; correct signature is `(String)`), and the packaging script's `find` pattern silently dropping one set of dex classes (`ClassNotFoundException` at launch). Display names that come back empty from the provider fall back to the document-id tail.

Verified on device end-to-end: folder pick → library populated (real filenames), entry tap → book opens and renders; document pick → book opens; VIEW cold start opens the pushed test book.

## 4. Library folder change freezes the UI (shared bug, both implementations)

**Symptom**: with a book open, choosing a new library directory left the UI stuck under the busy overlay.

**Diagnosis** (timing logs): the dialog (5.2 s, user time), the scan (~0.3 ms) and the library apply (~70 µs) all completed — afterwards nothing. The single `busy` bool had a quirky clear rule ("only clear when no book was ever parsed") ported faithfully from Qt; with a book open, a folder scan sets busy and its own completion path refuses to clear it. Permanent overlay = perceived freeze.

**Fixes (both implementations)**:

- Busy is now derived from three in-flight flags (parse/slice/scan), each cleared only by its own job (`refreshBusy()` in Qt, `refresh_busy()` in Rust). The Qt build had the identical bug (two call sites with the same condition) and got the same fix.
- Native pickers run on dedicated worker threads (results return over the event channel) instead of blocking the UI-thread callback inside a nested GTK/portal dialog loop.
- Folder scanning uses `file_type()` (getdents, no per-entry stat; symlinks still followed).

The Qt sidebar build also moved to the parse thread (`buildTocSidebarHtmlForBook()` returns the HTML inside `ParsedBook`; `applyBook` only assigns it), matching the Rust side. Qt desktop + Qt Android builds pass, and the Qt Android build was regression-tested on the same device (folder pick → scan → open book, no stuck overlay).

## 5. About dialog: GFM rendering

The Rust About dialog previously stripped Markdown to plain text. It now parses `CHANGES.md` with pulldown-cmark's GFM options and converts the result to the subset Slint's `StyledText` accepts (headings → bold paragraphs, tables → separator-joined lines, task markers kept, strikethrough/links/code native, images/footnotes degraded to text), because `StyledText::from_markdown` rejects the whole document if it contains headings/rules/blockquotes anywhere. Glyphs missing from the embedded fallback font (`− ☐ ☑ ☒ ☾ ⛶`) are replaced with safe equivalents. The Qt build already rendered Markdown natively (QML `MarkdownText`) and needed no change.

## 6. Chinese tofu in the system title bar

**Diagnosis**: the title string itself is correct UTF-8 (verified by codepoints); the in-app header renders it correctly. Under Wayland, GNOME/Mutter's server-side title-bar font stack lacks CJK fallback, so the book title shows as boxes in the OS title bar only (X11 was unaffected).

**Fix (Linux desktops)**: client-side decorations — `no-frame` removes the system title bar entirely, the in-app header becomes the title bar (draggable via `WindowMoveArea`, with self-drawn minimise/maximise/close buttons and an 8 px resize border). The OS window title (taskbar/overview) is additionally sanitised on Linux (falls back to “NestRead” outside the ASCII-safe set); other platforms keep the full title. Verified by screenshot on both Wayland and X11.

## 7. Verification summary

| Scenario | Result |
|---|---|
| Rust unit + integration tests (incl. GFM conversion, pagination fit, scanning) | ✅ green |
| Desktop release open of a large book (paginate + UI finish) | ✅ ~65 ms + ~1 ms |
| Desktop/Wayland screenshots (CSD, header, library) | ✅ |
| Android device (PHK110 / Android 16): cold start, VIEW open, SAF file/folder pickers, turns, drawers, dark mode | ✅ |
| Qt desktop build + Qt Android build and on-device regression (folder pick, scan, open) | ✅ |
| Wasm build/package/start path | ✅ (in-browser interaction still needs a real-browser pass; headless environments cannot run the winit-web loop — even a minimal example stays blank) |

## 8. Known leftovers

- iOS unverified (both implementations; structure only).
- Android: release signing, multi-ABI packaging, warm VIEW intents under `singleTask`; single-file picks still read the whole book into memory before copying to the cache.
- Desktop: drag-and-drop open not wired (Rust); page flip is a hinge approximation, not a true 3D leaf.
- The About dialog's final visual check is best done by opening “关于” on a real desktop/device (automated clicks on the shared desktop kept missing as windows moved); conversion correctness is covered by unit tests and the absence of markdown fallback in logs.

## Appendix: pre-commit checks

- `cargo test --manifest-path rust/Cargo.toml`
- `cmake --build build/qt` (Qt desktop) and the Qt Android toolchain build
- `bash rust/android/package-apk.sh install` (Rust Android packaging)
- Unified root build: `cmake -S . -B build -DCMAKE_PREFIX_PATH=<Qt>` then `cmake --build build`
