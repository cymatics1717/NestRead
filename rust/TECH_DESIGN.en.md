[简体中文](TECH_DESIGN.md) | **English**

# NestRead — Rust Implementation Design (Rust + Slint)

Version: 0.3.0
Code: `rust/Cargo.toml`, `crates/nestread-core/`, `crates/nestread-app/`
Behavioural spec: [`../TECH_DESIGN.md`](../TECH_DESIGN.md); original Qt implementation: [`../qt/TECH_DESIGN.md`](../qt/TECH_DESIGN.md)

## Contents

- [1. Background and Goals](#1-background-and-goals)
- [2. Overall Architecture](#2-overall-architecture)
- [3. Core Data Model](#3-core-data-model)
- [4. Opening Books and the Lazy Layer](#4-opening-books-and-the-lazy-layer)
- [5. Text Encodings](#5-text-encodings)
- [6. Chapter Loading and Link Resolution](#6-chapter-loading-and-link-resolution)
- [7. Pagination and Page Rendering](#7-pagination-and-page-rendering)
- [8. Local HTTP Preview](#8-local-http-preview)
- [9. Slint UI and Interaction](#9-slint-ui-and-interaction)
- [10. Threads, Generations and Lifecycle](#10-threads-generations-and-lifecycle)
- [11. Settings and Persistence](#11-settings-and-persistence)
- [12. Builds and Platforms](#12-builds-and-platforms)
- [13. Error Handling](#13-error-handling)
- [14. Performance and Memory Budgets](#14-performance-and-memory-budgets)
- [15. Known Limits and Next Steps](#15-known-limits-and-next-steps)
- [16. Verification Record](#16-verification-record)
- Appendix: Slint Interface

## 1. Background and Goals

This is a parallel Rust rewrite of the Qt implementation (`../qt/`), sharing its behavioural spec (see the root shared design: TOC/pagination semantics, preview protocol, settings keys, link-candidate order, acceptance corpus).

Key choices:

| Decision | Choice | Rejected alternatives | Rationale |
|---|---|---|---|
| UI toolkit | Slint | egui (weak interaction model), Tauri (WebView conflicts with the no-browser-engine goal and has no Wasm target), iced | Declarative UI closest to QML; native desktop/Android/iOS/Wasm coverage |
| Body rendering | Custom raster pages: cosmic-text shaping + per-pixel blending | Slint `Text` (subset tags only, no table/inline-image layout), WebView | Measurer and painter share one engine, so page heights fit by construction; tables/images/link rects stay controllable |
| Pagination measurement | Line-greedy packing (same semantics as the old unit slicer) | Reproducing QTextDocument unit measuring + repair loop | Line packing cannot overflow by construction; no repair loop needed |
| Storage | Entry index + lazy decompression + LRU (as before) | Disk extraction / whole-book residency | No disk permissions needed; `Path \| Bytes` source enum unifies desktop/Wasm/content streams |
| HTTP preview | tiny_http thread + pure core functions | axum (heavy), hand-rolled sockets | Endpoint logic ports byte-for-byte; transport stays swappable |

Non-goals match the Qt version: no full HTML/CSS engine, no JS, no PDF/MOBI/AZW3, and no true 3D page flip (approximated, §9).

## 2. Overall Architecture

```text
┌──────────────────────────────────────────────────────────────┐
│ Slint UI (AppWindow, ui/app.slint)                            │
│ header/footer, page layer (body / flip leaf), TOC+library     │
│ drawers, dialogs; TouchArea press/release/move, wheel, keys   │
└──────────────────────────────┬───────────────────────────────┘
                               │ properties / callbacks
┌──────────────────────────────▼───────────────────────────────┐
│ Reader state machine (app.rs, UI thread)                      │
│ open_book / load_link / page turns / flip / settings          │
│ three generation counters + per-job busy; worker results     │
│ drained from an mpsc channel by a 30 ms Slint timer           │
└──────┬───────────────────┬───────────────────┬───────────────┘
       │ parse (thread)     │ paginate (thread)  │ scan (thread)
┌──────▼──────┐   ┌────────▼────────┐   ┌──────▼──────┐
│ parse_book  │   │ paginate_chapter │   │ scan_folder │
└──────┬──────┘   └────────┬────────┘   └─────────────┘
┌──────▼───────────────────▼───────────────────────────────────┐
│ nestread-core (no UI dependencies)                            │
│ BookStore (zip index + dual LRU) · book/decode/library/       │
│ preview · layout (DOM→blocks→pages) · text (cosmic-text) ·    │
│ render (rasteriser)                                           │
└──────┬───────────────────────────────────────────────────────┘
       │ Arc<BookStore> + Arc<PreviewSnapshot> (Mutex cells)
┌──────▼───────────────────────────────────────────────────────┐
│ tiny_http preview thread (http.rs): serve_path + action feed- │
│ back channel                                                  │
└──────────────────────────────────────────────────────────────┘

Pixels: layout DrawItems → render_page RGBA raster → slint::Image
(SharedPixelBuffer) → Slint Image element
```

| File | Responsibility |
|---|---|
| `crates/nestread-core/src/store.rs` | Zip index, lazy decompression, byte/image LRUs (64 MiB each) |
| `crates/nestread-core/src/book.rs` | container/OPF/NCX/nav parsing, link-candidate resolution |
| `crates/nestread-core/src/decode.rs` | Declared-encoding sniffing + `encoding_rs` decoding |
| `crates/nestread-core/src/layout.rs` | DOM → block model, CSS subset, line-greedy pagination |
| `crates/nestread-core/src/text.rs` | cosmic-text engine: paragraph shaping, single-line drawing |
| `crates/nestread-core/src/render.rs` | Page rasterisation (rects, images, text, link underlines) |
| `crates/nestread-core/src/preview.rs` | Preview endpoints, sidebar/library-panel builders, HTML injection |
| `crates/nestread-core/src/library.rs` | Recursive library scan (same depth/sort rules as Qt) |
| `crates/nestread-core/src/settings.rs` | JSON settings model and cap rules |
| `crates/nestread-app/src/app.rs` | Slint wiring, state machine, gestures/keys/flip, timer drain |
| `crates/nestread-app/src/http.rs` | tiny_http server thread over shared snapshot cells |
| `crates/nestread-app/src/platform.rs` | Settings path, pickers, external open, Wasm file reading |
| `crates/nestread-app/ui/app.slint` | Declarative UI (window, drawers, dialogs, gesture areas) |

## 3. Core Data Model

As in the shared design §3. `BookSource::Path(PathBuf) | Bytes(Arc<Vec<u8>>)` unifies desktop paths, Wasm blobs and Android content streams (the Qt version needed three separate source paths).

Pagination output (`layout::SliceResult`): `pages: Vec<PageLayout>` — each page carries `items: Vec<DrawItem>`, `links: Vec<LinkRect>` and its logical size — plus `anchors: fragment → 0-based page` (first placement wins). `DrawItem` is `TextLine` (fragment texts/styles + box width + alignment; re-shaped at render time by the same engine), `Image` (entry or in-memory bytes + target size), or `Rect` (table borders/shading, rules). Link rects are logical page coordinates for hit-testing and hover.

## 4. Opening Books and the Lazy Layer

Matches the shared design §§4–5. Implementation notes:

- `BookStore::open_path/open_bytes` indexes only the central directory (skip symlinks; duplicate canonical keys last-wins; directory placeholders index but read empty). Zip access is serialised through `Mutex<ZipArchive>` over either `File` or a `MemReader` (`Read+Seek` over `Arc<Vec<u8>>`).
- Byte LRU: misses decompress by index only; entries over 64 MiB are served uncached. Image LRU is metered by decoded `w*h*4` and keeps oversize images after evicting everything (as before). The two budgets are independent pools, not one global budget.
- `parse_book`: container rootfiles deduped in order; every OPF contributes a rendition title (duplicates get a ` (OPF stem)` suffix); only the selected OPF is fully parsed (first non-empty `dc:title` under `metadata`; duplicate manifest ids last-wins; `linear="no"` spine items kept). EPUB3 nav preference: `epub:type` containing `toc`, then first nav with a direct `ol`, then first nav; an empty nav falls back to NCX and overwrites `tocRelDir`. NCX: first `navMap`, recursive `navPoint`s. Nav entries consider direct children only: title = first non-empty, link overwritten by every `a/link` with a non-empty path part, last child `ol` wins.
- Zip methods: store/deflate only (the `zip` crate's `deflate` feature) — bzip2/zstd entries fail to read, same limit as the old `QZipReader`, and dropping the C dependencies keeps Wasm/Android cross-builds viable.

## 5. Text Encodings

BOM → XML declaration → `<meta charset>` → `<meta content>` (first 1024 bytes) → valid UTF-8 → windows-1252/GB18030 heuristic by ASCII ratio. Gain over Qt: Shift-JIS/EUC-JP/EUC-KR now decode; cost: bad-byte resync follows `encoding_rs` (WHATWG) and may differ from the old generated tables on corrupt input.

## 6. Chapter Loading and Link Resolution

`resolve_chapter_link` implements the shared candidate order exactly (scheme URLs contribute their decoded path and drop the fragment; relative hrefs try book root → TOC dir → chapter dir; fragment-only → `ReloadCurrent`). The app layer (`activate_link`) opens http/https/mailto/tel externally (without setting a pending anchor — a deliberate fix of the old QML stale-anchor quirk), jumps in-chapter via the anchor map with a directional flip, and otherwise loads through the candidate resolver, recording the pending anchor for the next pagination result. No match is a silent no-op.

## 7. Pagination and Page Rendering

### 7.1 DOM → blocks (`layout::Builder`)

scraper (html5ever) parses the chapter. Container tags flatten recursively; block tags (p, h1–h6, blockquote, li, dt/dd, pre, figcaption) become paragraphs; tables become table blocks; list items carry a prefix (`• ` / `N. `) and indent; script/style/svg/math subtrees are skipped. Inline styling: b/strong, i/em, code (mono), sub/sup/small/rt scaling, links (theme colour + underline at render), `font` colour/size/face. Whitespace collapses per HTML rules (nbsp preserved); `<pre>` preserves. Images break the paragraph into standalone blocks (no same-line inline images); relative paths and `data:` URIs resolve, remote http images are skipped.

CSS subset: embedded `<style>` plus linked sheets (resolved against the chapter dir through the store); selectors: tag/class/id/compound/descendant; properties applied: font-weight/style/size, colour, text-align, text-decoration, vertical-align (scale only), font-family (mono detection), `display:none`, margins, line-height. Cascade: tag < class/id < inline style, source order within a level. Defaults: p margin-after 0.55em; h1 1.9em, h2 1.6em, …; blockquote indent 1.2em; li margin-after 0.25em; line height 1.35× (CSS line-height overrides).

### 7.2 Shaping (`text::TextEngine`)

One shared `Arc<Mutex<TextEngine>>` (FontSystem + SwashCache) serves measuring and drawing. Sub-paragraph shaping uses `set_rich_text` with per-span `CacheMetrics` for size scales; output lines carry fragments (text/style/relative x/width), top, height and paragraph byte ranges. Empty paragraphs yield one blank line.

Font-matching guard rails: cosmic-text's `Attrs::matches` filters by style/stretch only (not family), and an empty match list makes shaping panic with `expect("no default font found")`. Therefore (1) generic families (sans/mono/serif) resolve at startup to families that actually exist in the database, never to an unloaded font; (2) Android additionally loads the monospace and italic files under `/system/fonts`; (3) italic requests degrade to normal when the database has no italic face at all (upright is better than a panic). As a last line of defence the parse/slice workers run under `catch_unwind`: a panic becomes a `SliceFailed` event, the UI clears the busy state and reports an error instead of leaving the overlay up forever; the UI tolerates a poisoned engine mutex.

### 7.3 Line-greedy packing (`layout::Pager`)

Lines are placed one by one: a line that doesn't fit moves to the next page (a single line taller than the page is placed anyway — the accepted extreme-unit clipping, as on Qt). Paragraph top margins drop at page tops. Images scale by `min(pageW/w, pageH/h, 1)` and centre horizontally. Tables: equal columns (colspan merges), cells flow-laid-out recursively without a height limit, rows move whole to the next page if needed (oversize single rows overflow, as before), header shading + borders drawn. Anchors record their page as their line lands; link fragments emit logical rects.

### 7.4 Rasterisation (`render::render_page`)

Pages rasterise at `scale` (window scale-factor, clamped 0.5–4): background → rects/images (triangle resize, alpha blending) / text lines (re-shaped with the stored box width and alignment; theme link colour when the chapter set none) → link underlines near the baseline. Rendered pages cache by page index, invalidated by scale/theme changes; the flip leaf renders the outgoing page through the same cache.

### 7.5 Known edges

Underlines only for links, ruby `rt` shrinks but doesn't annotate, SVG/MathML skipped (as before), justified spacing approximate on re-shape, no text-indent, no same-line inline images, oversize table rows may exceed one screen.

## 8. Local HTTP Preview

Pure-function core + transport thread: `preview::serve_path(store, snapshot, path, query)` returns status/MIME/body/action; `http.rs` serves it from a tiny_http thread on an ephemeral loopback port over swappable `Arc<BookStore>` / `Arc<PreviewSnapshot>` cells (replaced atomically on book apply, including the applied-books counter and cached sidebar/library HTML). Actions flow back through the event channel. Endpoints, injected CSS/JS, sidebar stub-skipping (≤80 chars of body text and no `<img` in the first 64 KiB) and panel builders match the Qt implementation byte-for-byte; every response carries `no-store`. On Wasm the server never starts.

## 9. Slint UI and Interaction

On Linux desktops the window runs frameless (CSD: `no-frame` + `WindowMoveArea` dragging + self-drawn minimise/maximise/close buttons): GNOME/Mutter's server-side title bar lacks CJK glyph fallback, so a Chinese book title renders as tofu boxes there while the in-app header (our font stack) renders correctly — with CSD there is no system title bar at all. The OS window title (taskbar/overview) is additionally sanitised on Linux (falls back to “NestRead” when the book title leaves the ASCII-safe set); other platforms keep the full title.

The visual language follows Foliate (the pass is logged in `../docs/PROCESS.en.md`):

- **Palette**: light paper `#f7f3ec` / ink `#2a2622` / bars `#efe9df` / surface `#fbf8f3` / accent `#2f6b9a`; dark `#16181b` / `#e6e2da` / `#1e2126` / `#24262b` / `#8ab4f8`. `nestread-core`'s `PageColors` uses the same values so the rasterised page and the Slint window never show two different paper tones.
- **Measure**: body text is capped at 920 px and centred; padding is 14 px compact / 40 px desktop. Measured width = min(window − 2·padding, 920), giving book-like line lengths on wide monitors. Header 44 dp (mobile 44 + safe area), footer 44 dp (mobile 46 + safe area).
- **Hideable chrome**: a centre-band tap (30%–70% vertically) toggles header/footer on every platform; on desktop the 30 ms poll checks `last_chrome_activity` and hides them after 5 idle seconds, restoring on pointer movement over the page, wheel/tap activity or entering the reserved band. Both bars always keep their layout height (when hidden their background becomes the page colour and children are not instantiated), so toggling never changes the viewport or re-paginates (the old mobile behaviour re-sliced).
- **Header and menu**: TOC on the left, the book title (bold, elided) centred, then a fixed busy-indicator slot, day/night and “Menu”; the menu (`PopupWindow`) holds library, browser preview, fullscreen (desktop), rendition choice (multi-rendition), A−/A+ and about. Linux desktops also show minimise/maximise/close to the right of the menu.
- **Footer**: a Foliate-style navigation bar with just `‹`, a draggable whole-book progress slider and `›`; the chapter/page location sits above the slider (`readingProgress = (chapter + page fraction) / chapters`). While dragging, the reader chases the finger every 150 ms (`scrub-to`): inside a chapter it flips to the matching page, across chapters it loads the target and slides it in when ready (130 ms x/opacity animation), and the busy overlay stays hidden during the drag. On release `seek-to` lands on the final position (flipping as well when it stays in the same chapter). The old TOC/library/font/clock buttons and the separate status strip are gone (browser preview moved into the menu).
- **Drawers and dialogs**: TOC rows wrap over up to three lines (then elide; row height follows the content) while library file names stay single-line; flat rounded TOC/library rows (10% accent hover, 6% for expanded parents, no zebra or row borders), an 18 px bold title with a divider; dialogs share a surface colour, 1 px divider and 10 px radius.
- **Layout constants**: compact ≤640 px (`compact` is an out property read by Rust), drawer width `min(85%,420)` compact / `min(38%,520)` desktop, tree rows 44/36 px (or 1.5× font).

The window opens at 1280×800; minimum sizes are constrained by Rust-side window properties (Slint forbids width and min-width together, so only the initial size lives in `.slint`).

Input:

- Tap/swipe share one TouchArea (press/release): horizontal displacement ≥ max(48px, 12% width) and horizontally dominant → swipe turn (vertical swipes never turn); small displacements are taps — link hit-test first (logical coords), then the 28% edge zones (8%–92% vertically), then the centre-band (30%–70%) chrome toggle on every platform.
- Wheel via the TouchArea `scroll-event` (window-level scroll handlers don't exist in Slint 1.19), 180 ms throttle.
- Keyboard via FocusScope `capture-key-pressed` with `forward-focus` on the window; special keys arrive as private-use chars (ESC `\u{1b}`, arrows `\u{F700}`…, Home/End/PgUp/PgDn `\u{F729}/\u{F72B}/\u{F72C}/\u{F72D}`). Escape/Backspace close layers in order: error → about → rendition → TOC → library → flip → compact chrome → unhandled.
- Hover (non-compact desktop): link hit → pointer cursor + tooltip box.
- Flip animation is an approximation: the destination page becomes the base image immediately (as on Qt), the outgoing page shrinks hinge-side over the first half with a `0.28·sin` shade, 300 ms total; the flip is interruptible — a new page-turn request finishes it instantly and continues with the next page (fast repeated taps are not dropped); re-pagination, anchor jumps and Escape still finish it immediately.
- Drawers/dialogs: TOC drawer re-expands to depth 2 on every open; library doesn't auto-expand; parent-row tap toggles + activates, indicator tap only toggles; scrim taps close drawers; error/rendition/about dialogs are centred modal overlays sized by the old rules; the busy overlay blocks input. The About body is parsed with pulldown-cmark's GFM options and converted to the Slint StyledText subset (headings become bold paragraphs, tables become separator lines, task markers stay `[ ]`/`[x]`, strikethrough/links/code native, images/footnotes degrade to text); link clicks go through the `about-link` callback to the system browser.

## 10. Threads, Generations and Lifecycle

Three generation counters (book/slice/folder) plus a `busy` flag derived from three in-flight markers (parse/slice/scan; each completion clears only its own marker — the old single-flag scheme could leave the overlay stuck forever after changing the library folder with a book open): parse/paginate/scan run on spawned threads (inline on Wasm, still reporting through the same channel), results drain on the UI thread via a 30 ms Slint timer, stale generations are dropped without touching the markers. Viewport metrics are synthesised by the timer polling Slint's `content-w/h` out properties (Slint `changed` handlers don't fire for the initial layout pass, which otherwise starves pagination forever) and debounced 250 ms before applying (unchanged metrics are ignored; font changes re-report the current size with the new font size). Native file/folder pickers run synchronously on dedicated worker threads (results return over the same channel) instead of blocking the UI-thread callback inside a nested GTK/portal dialog loop. Position restore on pagination follows the old priority: pending anchor > jump-to-last > same-chapter proportional > first page. The preview server thread holds only the shared cells and reports actions through the same channel.

Native file/folder pickers run synchronously on a dedicated worker thread (results arrive over the same channel): calling a blocking GTK/portal dialog inside the UI-thread callback can deadlock against the outer event loop (nested Wayland/glib dispatch) and present as a hard freeze, so `open-file/folder` only spawns the thread (with a re-entry guard) and acts when the result lands.

## 11. Settings and Persistence

JSON at `dirs::config_dir()/nestread/settings.json` on desktop-class platforms (fallback `.config/nestread/settings.json`), `files/settings.json` in the app-private directory on Android; same keys and semantics as the shared design §10; `positions`/`pages`/`renditionChoices` evict the oldest key past 100 entries. Writes: `remember_position` stores chapter + page and updates `lastBook` (throttled to 1 s on page turns, immediate on chapter changes), font/dark immediately, folder choice for `lastFolder`. The saved page is restored after pagination and clamped to the actual page count. A missing file defaults the font size per platform (20 desktop / 17 mobile).

## 12. Builds and Platforms

| Platform | Status | Notes |
|---|---|---|
| Linux/macOS/Windows desktop | ✅ built and run-verified | winit + femtovg; system fonts via fontdb (CJK fallback likewise) |
| Android arm64 | ✅ verified on a real device (PHK110 / Android 16) | Manifest in `rust/android/` (activity is `BookPickerActivity`, a NativeActivity subclass that captures picker results); VIEW cold starts read the book into memory via JNI + ContentResolver (`read_view_intent_book`, run from `android_main` before the window exists); the file picker returns a SAF URI with persisted read permission, opened by path after a copy into the private cache (`pick_file_android`); the folder picker uses `ACTION_OPEN_DOCUMENT_TREE` plus a DocumentsContract tree scan, and tapping a library entry copies the book into the private `files/books/` cache (3 kept) before opening; safe-area uses the backend's real window insets; the Slint Android build script needs JDK 17 `javac`; the `.so` also carries a compatibility shim for `std::__ndk1::__hash_memory` (no longer exported by NDK 27/29 libc++_shared — see `lib.rs`); pickers run on worker threads polling static result fields |
| WebAssembly | ⚠️ build, wasm-bindgen packaging and startup path verified | No TCP preview (auto-disabled), whole-book in-memory reads, main-thread pagination, bundled Droid font; headless environments cannot run the winit-web loop (a 10-line minimal example stays blank too), so in-browser interaction still needs a real-browser pass |
| iOS | ❌ unverified | Structure only (embedded-font branch in `with_platform_fonts`) |

Build commands: see `rust/README.md` and the root unified entry (`nestread_rust` custom target in the root CMake, `make rust`).

## 13. Error Handling

| Case | Behaviour |
|---|---|
| Source file missing | Error dialog; no parse started, busy/generations untouched |
| Unreadable zip / missing container, rootfile, OPF | Specific error from the worker thread → dialog; previous book state intact |
| Empty spine | Refuse to open with an error |
| Missing chapter entry | Error dialog; no page result emitted |
| Missing/undecodable image | Image skipped silently |
| HTTP path outside the index | 404 |
| Rapid book/resize changes | Stale-generation results discarded |

## 14. Performance and Memory Budgets

Opening reads only the central directory plus a few metadata entries — cost scales with entry count, not decompressed size. Chapters decompress only themselves and used images; only one screen renders. Caches: 64 MiB bytes + 64 MiB decoded images (§4); rendered pages cache by index until scale/theme changes. Measured (integration test): a 40-paragraph mixed CJK chapter at 600×800/20px keeps every item bottom ≤801px, and the 2× raster has non-background pixels. First-use cost is dominated by one-time system font loading (~hundreds of ms, process-singleton engine).

## 15. Known Limits and Next Steps

1. Flip animation is approximate; a true 3D leaf needs Slint rotation/perspective support or a custom render layer.
2. Android: SAF pickers and tree scanning are wired; remaining work is multi-ABI packaging, signed releases, and warm VIEW intents (`onNewIntent` under `singleTask`). Changed: cold-start VIEW and both pickers are done.
3. Wasm: real-browser interaction regression (picker, turning, fonts); folder picking stays single-file by platform limits.
4. Desktop drag-and-drop not wired (winit drop events); body text isn't selectable (inherent to raster pages, matching the old Text).
5. Layout growth: text-indent, `<u>` underlines, same-line inline images, exact justified re-shaping, SVG rasterisation (resvg), fuller CSS selectors/inheritance.
6. One shared memory budget instead of per-channel pools; neighbour-chapter prefetch (page tables only, never whole-book extraction).
7. LAN exposure of the preview would need a session token and a fresh threat review (loopback by default).

## 16. Verification Record

This round (the Rust rewrite landing):

- Tests: `cargo test` — 13 unit + 5 integration green. Integration covers EPUB3 nested nav + anchors/links, EPUB2 NCX, dual-rendition title disambiguation and preview endpoints (root-alias content, version counter, rendition action, 404), per-page fit over a 40-paragraph chapter with footnote anchors, CJK shaping widths, library scan depth/sort/pruning, and panel HTML generation.
- Desktop runtime: debug and release binaries launched with a synthetic book; the HTTP preview served the current chapter (sidebar/toolbar injection, `<base>`, version counter) over real curl requests. A startup panic in library scanning on multibyte filenames (byte-sliced suffix check) was found and fixed during this verification.
- Android: `aarch64-linux-android` check and cdylib link pass; `nm -D` confirms the `android_main` export. A manually packaged APK (aapt2 link + d8 over the Slint backend Java classes + zipalign + apksigner debug signing) was installed on a PHK110 (Android 16, 1240×2772) and verified on device: cold start, VIEW-intent book open (JNI byte path), tap page turns, TOC/library drawers (scrim tap closes), and dark-mode toggle. Issues found and fixed via the device pass: `dlopen` failing on the missing `__hash_memory` symbol (compatibility shim added), the `.slint` width declaration overriding the backend's logical size and clipping the right side (declaration removed; desktop size now set from Rust), and CJK/Latin tofu from empty font fallback on Android (explicit `/system/fonts` file loading + custom fallback chain + compile-time embedded font import for Slint UI text);
- Wasm: `cargo build --target wasm32-unknown-unknown --lib` + `wasm-bindgen --target web` packaging succeed; startup panics (`SystemTime::now` unimplemented on the target, missing `visible`) were fixed and the run loop entry confirmed via console checkpoints. Headless Chrome/Firefox cannot run the winit-web event loop here (a minimal 10-line Slint example shows the same blank result), so rendered output and interaction remain unverified in this environment.
- Acceptance corpus and criteria: shared design §11; the Qt implementation's full record is in `../qt/TECH_DESIGN.md` §16.

## Appendix: Slint Interface

Properties (Rust → UI): `dark`, `bookTitle`, `serverUrl`, `busy`, `centerLabel` (chapter/page position), `readingProgress` (0–1 whole-book), `isMobile`, `safeTop/safeBottom`, `tocFontSize`, `tocRows/libraryRows` (flattened title/path/depth/has-children/expanded), `libraryCount`, `renditionTitles`, `currentRendition`, `chromeVisible`, `showToc/showLibrary/showRenditionDialog/showErrorDialog/showAboutDialog`, `errorText`, `aboutText`, `pageImage/flipFrontImage/flipping/flipForward/flipFrontWidth/flipShadeOpacity`, `linkHovered/linkTooltip/linkTipX/linkTipY`, `compact` (out, for Rust-side label/gesture math).

Callbacks (UI → Rust): `metrics-changed(w,h)`, `page-press/release/move(x,y)`, `wheel-turn(next)`, `key-event(text)->bool`, `prev-page/next-page`, `seek-to(p)`, `chrome-activity()`, `font-inc/dec`, `toggle-dark/fullscreen`, `toggle-toc/library`, `open-about/renditions`, `rendition-chosen(i)`, `open-file/folder`, `server-clicked`, `toc-toggle(i)/toc-activate(link)`, `library-toggle(i)/library-activate(path)`.
