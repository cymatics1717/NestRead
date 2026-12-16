[简体中文](CHANGES.md) | **English**

## 0.3.0

* Rewrite: the UI and backend were fully ported from Qt 6 C++/QML to Rust + Slint (the repository is now split into two subprojects: `qt/` (C++/Qt) and `rust/` (Rust + Slint)). Desktop (Linux/Windows/macOS), Android and WebAssembly share one codebase; the Android arm64 device pass and the Wasm build/start path are verified.
* Pagination: a custom cosmic-text line packer and rasteriser replaces the QTextDocument measuring slicer; only the current screen is rendered, with tables split by row, image scaling, footnote anchors and link hit areas.
* Encodings: switched to `encoding_rs`, adding Shift-JIS / EUC-JP / EUC-KR chapter support (previously GBK/Big5 only).
* Behaviour preserved: multi-rendition selection (with remembered choices and browser switching), browser preview (TOC sidebar, library panel, font scaling, poll-based auto-refresh), library scanning, reading-position/settings persistence, the same shortcuts and gestures.
* About page: the Rust build now parses `CHANGES.md` as GitHub Flavored Markdown via pulldown-cmark and renders it through Slint StyledText (headings, bold, lists, table rows, task markers, clickable links); glyphs missing from the embedded fallback font are replaced with safe equivalents. Linux desktops now use client-side decorations (no system title bar; the in-app header is the title bar), avoiding tofu boxes from missing CJK glyphs in the compositor's title font. The Qt build already rendered Markdown natively.
* UI (both implementations, Foliate-inspired): one warm-paper/ink palette with a shared accent colour, laid out like Foliate's reader: TOC on the left of the header, the book title centred, day/night and a menu on the right (library, browser preview, fullscreen, rendition, font size, about), and a footer reduced to ‹, a draggable whole-book progress slider (local preview while dragging, chapter jump on release) and ›; hideable header/footer (centre tap toggles; on desktop they auto-hide after 5 s idle and return on pointer activity or a tap in the reserved band; the bands keep their layout height so hiding never re-paginates); body text capped at a 920 px measure and centred; TOC/library drawers use flat rounded hover rows without zebra stripes or row borders; dialogs share one rounded surface style.
* Fixed (Rust build): shaping chapters with italic or monospace runs could panic inside cosmic-text (`no default font found`) when no font face matched, which used to leave the busy overlay stuck (frozen UI) or restart the UI as an empty page (seen as the app exiting). Generic families now point only at loaded fonts, Android additionally loads monospace and italic system fonts, and italic requests degrade to normal when the database has no italic face; panics in the parse/slice workers are caught and turn into a cleared busy state plus a “chapter layout failed” message instead of a freeze.
* Progress slider: dragging it now fast-forwards live — every 150 ms the reader chases the finger (real page flips within a chapter, chapter loads with a slide-in across chapters), lands on the final position on release, and hides the busy overlay while dragging so the preview stays continuous.
* TOC: long entries wrap over up to three lines (then elide) instead of being clipped to one line; library file names stay single-line.
* Page turns: the flip animation is now 300 ms instead of 500 ms and is interruptible (a new turn finishes the running flip and continues immediately, so fast repeated paging drops no input; both implementations).
* Synced fixes (Qt build): the stuck busy overlay after changing the library folder (now derived from parse/slice/scan in-flight flags) and TOC-sidebar construction moved to the parse thread (large-book switches no longer hitch the GUI thread); the Qt Android build passes the same on-device regression (folder pick, scan, open). The Rust build carries the same fixes plus threaded native pickers.
* Known gaps: approximated page-flip animation; iOS verification and desktop drag-and-drop still pending (see README). Desktop launch/open and the Android device pass (PHK110: VIEW open, SAF file/folder pickers, turns, drawers, dark mode) are verified.

## Earlier versions (Qt era, 0.2.0 and below)

> The entries below record the pre-0.3.0 Qt implementation (`qt/` subproject). Both implementations share this changelog; entries are tagged by implementation.

## 0.2.0

* Performance: decompression/parsing/library scans moved to worker threads with caching for repeat opens; style injection is now byte-level insertion (no more per-page DOM parsing).
* Cross-platform: removed all hard-coded `C:/ebook` developer-machine paths; added Android deployment settings.
* Storage: EPUBs now use a lazy-decompression in-memory virtual layer (entry index + on-demand decompression + LRU caches) instead of a disk extraction cache; images are served via `epub://` resource provider/network interceptor, consistently across platforms with no disk-write permission required.
* Mobile: narrow-screen touch layout (large buttons, edge-tap paging, center-tap toolbar toggle), removed the infinite breathing animation, file opening via `FileDialog`.
* Fixes: EPUB3 nav resolved via `properties="nav"`, EPUB2 NCX via `spine@toc` (the old code guessed by id="ncx" and had an `if(true||...)` dead branch); HTTP preview uses a single catch-all handler (no more hard-coded 5-level routes, path traversal intercepted); empty spines/versions no longer crash; paging past the first/last page no longer wraps around.
* Experience: remembers the last book and each book's reading chapter, font size and dark mode; the bottom toolbar shows chapter and page numbers; open/parse failures are reported in a dialog.
* Overlong-chapter pagination: chapters are measured and sliced to the real viewport width and font size, rendering only the current screen (C++ background slicing, including image scaling, table/long-paragraph re-splitting and anchor-to-page mapping) instead of one giant texture for the whole chapter; changing font size, rotating or resizing re-paginates while keeping position.
* WebAssembly: bundled CJK font fallback (previously no CJK font existed, so Chinese rendered as tofu boxes); books are read into memory once and then parsed/paginated, fixing the `invalid handle` crash when worker threads reopened `weblocalfile:` files; Asyncify enabled so picked files can be read in the browser; the local preview server disables itself on this platform.
* Encodings: chapters and TOC/metadata are decoded per their declarations, with new GBK and Big5 (Simplified/Traditional) support — such books previously showed garbled Chinese.
* About dialog: fixed horizontal-overflow clipping on all three platforms and the blank content in Android landscape (ScrollView/TextEdit width binding and page-height-based dialog sizing); now wraps at the viewport width, sizes to the window, opens scrolled to the top, and adds an app-name/version header and a “确定” button; link colors are readable on the light dialog.
* Reading gestures: horizontal swipe paging added (touch and mouse drag; vertical swipes don't misfire, tap paging and link taps unaffected); top and bottom bars slimmed on mobile (status strip 32dp, footer 44dp, header 46dp, plus safe-area insets).
* Android: production package name `com.nestwhile.nestread` with an app icon and pinned min/target SDK (28/36); fixed non-fullscreen window, compact-footer overflow (A−/A+ unreachable), toolbar contrast, `☾/⛶` tofu glyphs, Back exiting the app with a drawer open, and invisible white-on-white status icons; library folder selection now uses `selectedFolder` (previously selecting Download still scanned nothing); `content://` books (picker / Open-with) are copied to a private cache in the background for reading, and EPUBs can be opened directly from a file manager's “Open with”. The full reading flow is verified on a real Android 16 device.

## 0.1 features
[GFM]-style checklist, ☐☒☑

* [ ] ☑ EPUB 2.0 and EPUB 3.0 TOC parsing.
* [ ] ☑ [Qt HTTP Server]. Local browser preview for every page.
* [ ] ☑ EPUB with multiple renditions [multiple-rendition].
* [ ] ☑ Windows/Linux/macOS, lightweight, no extra browser engine.
* [x] ☒ ~~PDF, MOBI, AZW3 support~~

---
* [ ] ☑ UI: paging effects, animation transitions, mouse and keyboard interaction
* [ ] ☑ UI: page background, breathing-light effect
* [x] ☒ UI: ~~adaptive image sizing~~


## Notes
---
- Qt's `Text` component supports RichText as an HTML4 subset, so HTML5 elements like `<svg>` are unsupported.
- Fully decompressing large books can be slow; consider parsing/loading only the specified chapter file, and preloading adjacent chapters — this can greatly improve the reader's open experience. [ref-urls]
---

## Extras

### EPUB 3 ebook resources
Sample files: [epub3-samples]

### Qt text rendering
---------------------------------------

- Qt rich-text support, an HTML4 subset: [Text.RichText]
- Qt Markdown support (CommonMark + GitHub): [Text.MarkdownText]


[multiple-rendition]: https://www.w3.org/TR/epub-multi-rend-11/#container
[epub3-samples]: https://idpf.github.io/epub3-samples/30/samples.html
[1]: https://www.qt.io
[Text.RichText]: https://doc.qt.io/qt-6/richtext-html-subset.html
[Text.MarkdownText]: https://doc.qt.io/qt-6/qml-qtquick-text.html#textFormat-prop
[GFM]: https://github.github.com/gfm/#task-list-items-extension-
[ref-urls]: https://tech.qimao.com/qian-xi-epub-ge-shi-ji-jie-xi-she-ji/
[Qt HTTP Server]: https://www.qt.io/blog/2019/02/01/qhttpserver-routing-api
