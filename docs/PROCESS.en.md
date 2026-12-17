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

## 9. Foliate-inspired UI pass (both implementations)

**Goal**: use Foliate as the reference for the reading experience (local code checkout at `../foliate`) and raise the polish of both the Qt and the Rust UIs without changing reading logic.

**Changes**:

- One design-token set: warm paper background, ink text, bar/surface/accent colours for light and dark, mirrored in `nestread-core`'s `PageColors` so the rasterised page and the window no longer show two different paper tones;
- Body text capped at a 920 px measure and centred (40 px desktop padding, 14 px compact), giving book-like line lengths on wide screens;
- Hideable header/footer: centre-band tap toggles; on desktop they auto-hide after 5 idle seconds and return on pointer movement, wheel/tap activity or entering the reserved band;
- Layout moved toward Foliate: TOC on the header's left, the book title centred, day/night and a menu on the right (library, browser preview, fullscreen, rendition, font size, about), and a footer reduced to `‹`, a draggable progress slider and `›` (chapter jump on release); the clock and the `Main.qml` status strip are gone;
- Flat rounded TOC/library rows (accent hover tint, no zebra stripes or row borders);
- Dialogs share a surface colour, divider and 10 px radius; `ChromeButton.qml` unifies header/footer buttons.

**Implementation notes**:

- In Slint both bars always keep their layout height: when hidden only the background changes to the page colour and children are not instantiated; desktop auto-hide is driven by the existing 30 ms poll checking `last_chrome_activity`. The first attempt used `visible` to remove the bars, which changed the viewport and re-paginated, so it became “fixed height + hidden content”.
- In Qt a fixed-`implicitHeight` `Item` wraps each `ToolBar` so the `Page` content area never changes on toggle; a 1 s poll of `Date.now()` idle time decides auto-hide.
- A transparent `MouseArea`/`TouchArea` over the reserved band restores the bars on pointer entry or click (once hidden there is nothing else to trigger it).
- One text-replacement accident: a patch keyed on `    footer: Item {` matched the About dialog's footer first and swallowed the dialog tail, the rendition dialog and the Page header/footer. A brace-balance check and `qmllint` caught it immediately; the file was rebuilt structurally and re-checked with `qmllint` and at runtime. Lesson: use unique context for textual QML patches and check brace balance after every replacement.

**Verification**:

- X11 captures sampled by window id: the bands are bar-coloured at 2 s and page-coloured at 9 s (auto-hide works), and the body region contains text pixels; both run error-free under Wayland too;
- `cargo test` green (11 core + 5 integration + 1 app);
- Qt desktop build, Qt Android build (Gradle needs `JAVA_HOME` pointing at JDK 17) and the Rust Android APK (`rust/android/package-apk.sh`) all pass. No Android device is connected right now, so there was no on-device regression pass.

## 10. Android page-turn freeze (cosmic-text font panic)

**Symptom**: on Android, opening 《赢回专注力》 and paging into a chapter left the UI completely unresponsive; after the first fix it no longer froze, but the app fell back to an empty reader page (looked like it exited).

**Diagnosis**: a diagnostic Android build temporarily forced `NESTREAD_TIMING` on and added `[nestread]` logs (book switch, slicing, rendering, lock waits, a 1 s heartbeat, the three busy markers). The reproduction showed:

```
slice worker locked gen=4
thread '<unnamed>' panicked at cosmic-text .../shape.rs:275:33:
no default font found
tick busy=true flip=false page=6/8 chapter=9/24 ...
```

After the slicing worker panicked it never sent `SliceDone`, so `busy_slice` stayed true forever and the busy overlay covered the whole UI.

**Root cause**: cosmic-text's font matching (`Attrs::matches`) filters by style/stretch only; when the match list is empty, shaping panics at `expect("no default font found")`.

1. First layer: the generic font families were set to `Noto Sans Mono`, which Android never loaded → monospace text triggered it.
2. Second layer: the database had no italic face at all (Android loaded regular weights only), so italic runs requesting `Style::Italic` hit it again; this time on the UI thread while rendering the current page, after which the Android backend restarted the UI as an empty page.

**Fixes**:

- Resolve the sans/mono/serif generic families to families that actually exist in the database at startup (unit-tested);
- Load monospace and italic system fonts on Android; degrade italic requests to normal when no italic face exists;
- Wrap the parse/slice workers in `catch_unwind`: a panic becomes a `SliceFailed` event that clears the busy state and shows an error; the UI ignores mutex poisoning when locking the engine.

**Verification**: the user re-tested on the PHK110 and confirmed it is OK (no freeze/exit); `cargo test` green with 13 core + 5 integration + 1 app test; Qt desktop and Rust Android APK builds pass.

**Lessons**: a worker panic must always clear the busy state; font-matching failures can come from style, not just family.

## 11. UI toolkit re-evaluation: GPUI instead of Slint? (2026-12-17)

**Question**: could Slint be replaced with Rust + GPUI, and what other candidates exist given the full-platform goal?

**GPUI verdict**: technically feasible for desktop only; not viable while Android / iOS / Wasm must be kept.

- GPUI is Zed's own GPU UI framework and covers desktop only (macOS/Windows/Linux, with a relatively new Linux backend) — there are no mobile or Wasm backends, while `nestread-app` currently builds for desktop, Android (`backend-android-activity-06` + JNI) and wasm32 (`wasm-bindgen` / `web-sys`).
- Maturity: no stable crates.io release (usually a git dependency on the Zed repo), frequent breaking API changes, and sparse documentation, widgets and ecosystem; IME, accessibility and clipboard details have to be handled by hand.
- Migration scope: `nestread-core` is UI-agnostic and unaffected; only `nestread-app` changes: `build.rs`, `Cargo.toml`, the 912-line `ui/app.slint`, and the Slint usage in `src/app.rs` (ModelRc/VecModel, Timer, SharedPixelBuffer images, StyledText markdown, Android integration).
- If the motivation is performance: Slint already renders on the GPU, so the gain is doubtful; for a desktop-only swap, egui / iced / Dioxus have more stable ecosystems than GPUI.

**Full-platform candidate matrix** (D desktop / A Android / I iOS / W Web-Wasm):

| Option | D | A | I | W | Maturity / notes |
|---|---|---|---|---|---|
| **Slint** (current) | ✅ | ✅ | ✅ | ✅ | Native rendering, Rust-first with a declarative DSL; multi-platform is an official goal, small community |
| **Makepad** | ✅ | ✅ | ✅ | ✅ | Pure Rust + its own DSL, backends for every target; but very young, thin docs, rough edges around IME/accessibility |
| **egui / eframe** | ✅ | ⚠️ | ❌ | ✅ | Desktop and wasm are solid; Android runs through winit but is unofficial; no real iOS path; immediate mode, weaker CJK IME and interaction model |
| **Dioxus (Blitz renderer)** | ✅ | ⚠️ | ⚠️ | ✅ | HTML/CSS-like; mobile is still experimental and the API moves fast |
| **Tauri 2** | ✅ | ✅ | ✅ | — | WebView approach: desktop and mobile are supported, but “Web” is just the web page itself — there is no unified Wasm build; the UI is HTML/JS |
| **Qt/QML** (`qt/` already in the repo, or CXX-Qt) | ✅ | ✅ | ✅ | ✅ | The most mature option, already proven in this project; but the UI is QML, the toolchain is C++/CMake, and Qt licensing needs attention |
| **Flutter + Rust core** (flutter_rust_bridge) | ✅ | ✅ | ✅ | ✅ | Mature rendering on all platforms; but the UI language becomes Dart and Rust only keeps the core |
| **iced** | ✅ | ❌ | ❌ | ⚠️ | Desktop-focused, no mobile roadmap |
| **Xilem / Masonry** | ✅ | ❌ | ❌ | ❌ | Experimental, desktop only |

**Takeaways**:

- For pure Rust + native rendering + all platforms, the real choices are **Slint and Makepad**; egui lacks iOS, iced/Xilem lack mobile, and Dioxus mobile is still experimental.
- If a WebView is acceptable, **Tauri 2** covers desktop and mobile, but it is not native rendering and has no unified Wasm target (the same reasons it was rejected in section 0).
- If a non-Rust UI layer is acceptable, **Qt/QML** (already fully implemented here) and **Flutter** are the most mature all-platform routes, with Rust kept as the core.
- For a reader, CJK IME, text input and accessibility matter far more than a few milliseconds of rendering, so the hidden risks of young toolkits count heavily.

**Decision**: keep Slint for now; if an alternative is to be prototyped, **Makepad** first, then **Dioxus mobile**.

## 12. Restoring reading history on Android launch (2026-12-17)

**Goal**: on Android, each launch should restore the last ebook, its reading position and the library folder.

**State and breakages**: `Settings` already had `last_book` / `last_folder` / `positions` and startup already tried to restore them, but three links were broken on Android, so every cold start effectively began from defaults:

1. **Unwritable settings path**: `platform::settings_path()` used `dirs::config_dir()`, which has no usable value on Android; it fell back to `.config/nestread/settings.json` relative to the process CWD and writes failed silently.
2. **SAF grants not persisted**: the pickers never called `takePersistableUriPermission`, so `content://` grants died with the process; even a remembered folder URI could not be read again.
3. **Inconsistent position keys**: opening a `content://` book set `book_path` to the private cache copy, while restore looked the chapter up under the original URI, so it never matched; `last_book` stored the cache path or a display name, which could be evicted or never exist.

**Fixes**:

- On Android, `platform::settings_path()` now uses the app-private `filesDir/settings.json` (JNI `getFilesDir()` via the activity stashed by `stash_activity`); desktop/other platforms keep the system config dir.
- `BookPickerActivity.onActivityResult` calls `takePersistableUriPermission(READ)` on the returned URI, and the picker intents carry `FLAG_GRANT_READ_URI_PERMISSION | FLAG_GRANT_PERSISTABLE_URI_PERMISSION`, so library-tree and single-file grants survive restarts.
- One book identity, `book_key()`: the original URI for `content://`, the local path otherwise; positions, rendition choices and `last_book` are all saved and restored under it.
- Page persistence: `Settings` gains a `pages` map (serde-default so old JSON still loads), `remember_position` records chapter and page together; page turns/finished pagination save at most once per second, chapter changes save immediately, and restore is applied after pagination and clamped to the real page count (safe when font size or device changes the count).
- Android's "Open file…" now returns the SAF URI instead of only bytes, so single-file opens follow the same restorable path as library entries.

**Verification**: `cargo test` green (14 core + 5 integration + 1 app); `cargo check` passes for host, wasm32 and aarch64-linux-android. APK packaging and an on-device regression are still pending (no device connected).

## Appendix: pre-commit checks

- `cargo test --manifest-path rust/Cargo.toml`
- `cmake --build build/qt` (Qt desktop) and the Qt Android toolchain build
- `bash rust/android/package-apk.sh install` (Rust Android packaging)
- Unified root build: `cmake -S . -B build -DCMAKE_PREFIX_PATH=<Qt>` then `cmake --build build`
