//! NestRead application: Slint UI wiring + the reader state machine.
//!
//! The state machine mirrors the former Qt `EpubReader` (generation counters
//! for parse/slice/scan, per-job busy tracking, rendition auto-picker rules,
//! pagesReady position priorities, settings remember-on-chapter-change).
//! Parsing, pagination and library scans run on worker threads (inline on
//! WebAssembly) and report back through one channel drained by a Slint
//! timer, so stale results are discarded exactly like the Qt original.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::cell::RefCell;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nestread_core::book::{
    parse_book, resolve_chapter_link, LinkResolution, ParsedBook, RenditionInfo, TocEntry,
};
use nestread_core::layout::{paginate_chapter, PageMetrics, SliceResult};
use nestread_core::library::{count_files, scan_folder_recursive, LibraryEntry};
use nestread_core::paths::{clean_rel_path, local_path, rel_dir, split_fragment};
use nestread_core::preview::{
    build_library_panel_html, build_toc_sidebar_html, PreviewSnapshot,
};
use nestread_core::render::{render_page, PageColors};
use nestread_core::settings::Settings;
use nestread_core::store::{BookSource, BookStore};
use nestread_core::text::TextEngine;

use crate::http::{self, ServerEvent};
use crate::platform;

slint::include_modules!();

fn timing_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NESTREAD_TIMING").is_some())
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Diagnostic log line for freeze investigations. Gated like `tlog` so the
/// noise disappears from normal builds once NESTREAD_TIMING is off.
macro_rules! nlog {
    ($($arg:tt)*) => {
        if timing_enabled() {
            eprintln!("[nestread] {}", format_args!($($arg)*));
        }
    };
}

fn tlog(label: &str, started: Instant) {
    if timing_enabled() {
        eprintln!("[timing] {label}: {:?}", started.elapsed());
    }
}

const ABOUT_HEADER: &str = "**NestRead** {version}\n\n轻量 EPUB 阅读器（桌面 / Android / WebAssembly）\n\n";

struct ParseOutcome {
    book: ParsedBook,
    store: Arc<BookStore>,
    source: BookSource,
    hint: String,
    is_bytes: bool,
    /// Built on the parse worker (reads spine entries for stub detection);
    /// kept off the UI thread.
    sidebar_html: String,
}

enum WorkerEvent {
    ParseDone { gen: u64, chapter: usize, result: Result<ParseOutcome, String> },
    SliceDone {
        gen: u64,
        rel: String,
        result: SliceResult,
        rendered: HashMap<usize, Arc<(u32, u32, Vec<u8>)>>,
        render_key: (u32, bool),
    },
    ScanDone { gen: u64, entries: Vec<LibraryEntry> },
    SliceFailed { gen: u64, rel: String, message: String },
    Server(ServerEvent),
    #[allow(dead_code)] // constructed only on wasm32
    WasmPicked { name: String, bytes: Vec<u8> },
    PickedFile(Option<platform::PickedBook>),
    PickedFolder(Option<String>),
}

/// Duration of the page-flip animation in seconds. The Qt build uses the
/// same value (EPage.qml `flipAnim.duration`).
const FLIP_SECS: f32 = 0.3;

struct Flip {
    dir: i32,
    started: Instant,
}

pub struct Reader {
    settings: Settings,
    settings_path: PathBuf,
    // Book state
    store: Option<Arc<BookStore>>,
    source: Option<BookSource>,
    source_hint: String,
    source_is_bytes: bool,
    book_path: String,
    title: String,
    spines: Vec<String>,
    spine_index: HashMap<String, usize>,
    html_paths: HashSet<String>,
    toc: Vec<TocEntry>,
    toc_rel_dir: String,
    renditions: Vec<RenditionInfo>,
    rendition_titles: Vec<String>,
    current_rendition: usize,
    current_chapter: usize,
    current_rel_dir: String,
    current_chapter_rel: String,
    current_html: Vec<u8>,
    // Pagination
    metrics: Option<PageMetrics>,
    pending_metrics: Option<(f32, f32, Instant)>,
    last_seen_size: Option<(f32, f32)>,
    slice: Option<SliceResult>,
    slice_id: u64,
    page_name: String,
    current_page: usize, // 1-based
    pending_anchor: String,
    jump_to_last: bool,
    /// (chapter, page) restored from settings; applied once the chapter's
    /// pagination arrives (page counts depend on metrics/font size).
    pending_restore_page: Option<(usize, usize)>,
    // Async bookkeeping
    busy: bool,
    busy_parse: bool,
    busy_slice: bool,
    busy_scan: bool,
    book_gen: u64,
    folder_gen: u64,
    slice_gen: u64,
    applied_books: u64,
    // Library
    library: Vec<LibraryEntry>,
    // Rendition picker
    suppress_rendition_picker: bool,
    rendition_auto_path: String,
    // Preview payloads (cached, rebuilt on apply)
    toc_sidebar_html: String,
    library_panel_html: String,
    // Infra
    engine: Arc<Mutex<TextEngine>>,
    events: Sender<WorkerEvent>,
    shared_store: http::SharedStore,
    shared_snap: http::SharedSnapshot,
    // Interaction
    dialog_open: bool,
    flip: Option<Flip>,
    last_flip_at: Option<Instant>,
    // Hold-to-repeat on the footer page buttons (-1 prev, +1 next, 0 idle).
    repeat_dir: i32,
    press: Option<(f32, f32)>,
    fullscreen: bool,
    // Last user interaction with the chrome; the poll timer hides the
    // header/footer on desktop after a few idle seconds (Foliate behaviour).
    last_chrome_activity: Instant,
    // Progress-slider scrubbing: chase the finger by loading chapters (or
    // flipping pages within the current chapter) at a bounded rate.
    scrubbing: bool,
    scrub_target: f32,
    scrub_last_load: Instant,
    scrub_dir: i32,
    // Rendering
    rendered: HashMap<usize, slint::Image>,
    rendered_bytes: HashMap<usize, Arc<(u32, u32, Vec<u8>)>>,
    rendered_bytes_key: (u32, bool),
    rendered_scale_bits: u32,
    rendered_dark: bool,
    // Tree expansion state (index paths like "0.2.1")
    toc_expanded: HashSet<String>,
    lib_expanded: HashSet<String>,
    // Settings write throttling for page turns (chapter changes save eagerly).
    last_settings_save: Instant,
}

fn spawn_or_run<F: FnOnce() + Send + 'static>(f: F) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(f);
    #[cfg(target_arch = "wasm32")]
    f();
}

fn make_engine() -> TextEngine {
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    {
        TextEngine::with_platform_fonts()
    }
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    {
        TextEngine::new()
    }
}

impl Reader {
    fn new(events: Sender<WorkerEvent>, shared_store: http::SharedStore, shared_snap: http::SharedSnapshot) -> Reader {
        let settings_path = platform::settings_path();
        let settings_existed = settings_path.exists();
        let mut settings = Settings::load(&settings_path);
        if !settings_existed {
            settings.font_size = platform::default_font_size();
        }
        Reader {
            settings,
            settings_path,
            store: None,
            source: None,
            source_hint: String::new(),
            source_is_bytes: false,
            book_path: String::new(),
            title: String::new(),
            spines: Vec::new(),
            spine_index: HashMap::new(),
            html_paths: HashSet::new(),
            toc: Vec::new(),
            toc_rel_dir: String::new(),
            renditions: Vec::new(),
            rendition_titles: Vec::new(),
            current_rendition: 0,
            current_chapter: 0,
            current_rel_dir: String::new(),
            current_chapter_rel: String::new(),
            current_html: Vec::new(),
            metrics: None,
            pending_metrics: None,
            last_seen_size: None,
            slice: None,
            slice_id: 0,
            page_name: String::new(),
            current_page: 1,
            pending_anchor: String::new(),
            jump_to_last: false,
            pending_restore_page: None,
            busy: false,
            busy_parse: false,
            busy_slice: false,
            busy_scan: false,
            book_gen: 0,
            folder_gen: 0,
            slice_gen: 0,
            applied_books: 0,
            library: Vec::new(),
            suppress_rendition_picker: false,
            rendition_auto_path: String::new(),
            toc_sidebar_html: String::new(),
            library_panel_html: String::new(),
            engine: {
                let t = Instant::now();
                let e = Arc::new(Mutex::new(make_engine()));
                tlog("TextEngine::new (font load)", t);
                e
            },
            events,
            shared_store,
            shared_snap,
            dialog_open: false,
            flip: None,
            last_flip_at: None,
            repeat_dir: 0,
            press: None,
            fullscreen: false,
            last_chrome_activity: Instant::now(),
            scrubbing: false,
            scrub_target: 0.0,
            scrub_last_load: Instant::now(),
            scrub_dir: 0,
            rendered: HashMap::new(),
            rendered_bytes: HashMap::new(),
            rendered_bytes_key: (0, false),
            rendered_scale_bits: 0,
            rendered_dark: false,
            toc_expanded: HashSet::new(),
            lib_expanded: HashSet::new(),
            // Far enough in the past that the first position save goes through.
            last_settings_save: Instant::now() - Duration::from_secs(10),
        }
    }

    fn save_settings(&self) {
        self.settings.save(&self.settings_path);
    }

    /// Throttled variant for page turns: the position lives in memory on
    /// every change, but flash writes happen at most once per second.
    fn save_settings_throttled(&mut self) {
        if self.last_settings_save.elapsed() >= Duration::from_secs(1) {
            self.last_settings_save = Instant::now();
            self.save_settings();
        }
    }

    /// Stable identity of the open book for persisted state: the SAF URI
    /// when there is one (it survives restarts and cache eviction), else the
    /// local path. Keeping this consistent between save and restore is what
    /// makes "reopen at the last position" work on Android.
    fn book_key(&self) -> String {
        if self.source_hint.starts_with("content://") {
            self.source_hint.clone()
        } else if self.book_path.is_empty() {
            local_path(&self.source_hint)
        } else {
            self.book_path.clone()
        }
    }

    fn remember_position(&mut self) {
        if self.book_path.is_empty() && self.source_hint.is_empty() {
            return;
        }
        let key = self.book_key();
        self.settings
            .remember_position(&key, self.current_chapter, self.current_page);
    }

    /// The UI busy flag is derived from the three job kinds. (The Qt
    /// original used one bool with a quirky clear rule that could leave
    /// the overlay stuck forever after a folder change with a book open;
    /// per-job flags make each completion clear exactly its own bit.)
    fn refresh_busy(&mut self, ui: &AppWindow) {
        let busy = self.busy_parse || self.busy_slice || self.busy_scan;
        if self.busy != busy {
            nlog!(
                "busy {} -> {} (parse={} slice={} scan={})",
                self.busy, busy, self.busy_parse, self.busy_slice, self.busy_scan
            );
            self.busy = busy;
        }
        // While the progress slider is dragged the overlay would flash on
        // every intermediate chapter load; keep the page interactive and let
        // the chase catch up in the background.
        ui.set_busy(busy && !self.scrubbing);
    }

    fn error(&self, ui: &AppWindow, msg: &str) {
        ui.set_error_text(msg.into());
        ui.set_show_error_dialog(true);
    }

    fn page_count(&self) -> usize {
        self.slice.as_ref().map(|s| s.pages.len().max(1)).unwrap_or(1)
    }

    fn sync_center_label(&self, ui: &AppWindow) {
        let label = if !self.spines.is_empty() {
            format!(
                "{}/{} · {}/{}",
                self.current_chapter + 1,
                self.spines.len(),
                self.current_page.min(self.page_count()).max(1),
                self.page_count()
            )
        } else if ui.get_compact() {
            "未打开".to_string()
        } else {
            "尚未打开书籍（点“书库 → 打开文件…”或拖入 .epub 文件）".to_string()
        };
        ui.set_center_label(label.into());
        let progress = if self.spines.is_empty() {
            0.0
        } else {
            let pages = self.page_count().max(1) as f32;
            let in_chapter = self.current_page.saturating_sub(1) as f32 / pages;
            ((self.current_chapter as f32 + in_chapter) / self.spines.len() as f32)
                .clamp(0.0, 1.0)
        };
        ui.set_reading_progress(progress);
    }

    /// Any interaction keeps the chrome alive and reveals it when hidden.
    fn chrome_activity(&mut self, ui: &AppWindow) {
        self.last_chrome_activity = Instant::now();
        if !ui.get_chrome_visible() {
            ui.set_chrome_visible(true);
        }
    }

    /// Desktop-only auto-hide: Foliate's window controls disappear while
    /// reading. Bars keep their layout height, so this never re-paginates.
    fn maybe_autohide_chrome(&mut self, ui: &AppWindow) {
        if self.spines.is_empty()
            || ui.get_is_mobile()
            || self.busy
            || self.repeat_dir != 0
            || !ui.get_chrome_visible()
            || ui.get_show_toc()
            || ui.get_show_library()
            || ui.get_show_about_dialog()
            || ui.get_show_error_dialog()
            || ui.get_show_rendition_dialog()
        {
            return;
        }
        if self.last_chrome_activity.elapsed() >= Duration::from_secs(5) {
            ui.set_chrome_visible(false);
        }
    }

    fn push_snapshot(&self) {
        let snap = PreviewSnapshot {
            spines: self.spines.clone(),
            current_chapter: self.current_chapter,
            html_paths: self.html_paths.clone(),
            spine_index: self.spine_index.clone(),
            applied_books: self.applied_books,
            toc_sidebar_html: self.toc_sidebar_html.clone(),
            library_panel_html: self.library_panel_html.clone(),
            renditions: self.renditions.clone(),
            rendition_titles: self.rendition_titles.clone(),
            current_rendition: self.current_rendition,
        };
        http::set_snapshot(&self.shared_snap, snap);
    }

    // -- opening ------------------------------------------------------------

    fn open_book(&mut self, ui: &AppWindow, path: &str, chapter: usize) {
        let path = path.trim();
        if path.is_empty() {
            return;
        }
        nlog!("open_book path={path:?} chapter={chapter}");
        if !platform::file_exists(path) {
            nlog!("open_book: file does not exist");
            self.error(ui, &format!("文件不存在：{}", local_path(path)));
            return;
        }
        let (source, hint, is_bytes) = if path.starts_with("content://") {
            // This copy can take a while for large books and runs on the UI
            // thread: time it so a freeze here is visible in the log.
            let t = Instant::now();
            nlog!("content_book_to_cache start (UI thread)");
            let cached = platform::content_book_to_cache(path);
            tlog("content_book_to_cache (UI thread)", t);
            nlog!("content_book_to_cache done cached={}", cached.is_some());
            match cached {
                Some(p) => (BookSource::Path(p), path.to_string(), false),
                None => (BookSource::Path(PathBuf::from(path)), path.to_string(), false),
            }
        } else {
            (BookSource::Path(PathBuf::from(local_path(path))), path.to_string(), false)
        };
        self.start_parse(ui, source, hint, None, chapter, is_bytes);
    }

    fn open_book_with_saved(&mut self, ui: &AppWindow, path: &str) {
        let key = local_path(path);
        let saved = self.settings.saved_chapter(&key);
        let saved_page = self.settings.saved_page(&key);
        nlog!("open_book_with_saved path={path:?} saved_chapter={saved} saved_page={saved_page}");
        self.pending_restore_page = if saved_page > 1 { Some((saved, saved_page)) } else { None };
        self.open_book(ui, path, saved);
    }

    fn open_book_bytes(&mut self, ui: &AppWindow, name: &str, bytes: Vec<u8>, chapter: usize) {
        let source = BookSource::Bytes(Arc::new(bytes));
        self.start_parse(ui, source, name.to_string(), None, chapter, true);
    }

    fn start_parse(
        &mut self,
        ui: &AppWindow,
        source: BookSource,
        hint: String,
        override_opf: Option<String>,
        chapter: usize,
        is_bytes: bool,
    ) {
        self.book_gen += 1;
        let gen = self.book_gen;
        nlog!("start_parse gen={gen} hint={hint:?} bytes={is_bytes} chapter={chapter}");
        self.busy_parse = true;
        self.refresh_busy(ui);
        let events = self.events.clone();
        spawn_or_run(move || {
            nlog!("parse worker start gen={gen} hint={hint:?}");
            let t_parse = Instant::now();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (|| -> Result<ParseOutcome, String> {
                let store = match &source {
                    BookSource::Path(p) => Arc::new(BookStore::open_path(p.clone())?),
                    BookSource::Bytes(b) => Arc::new(BookStore::open_bytes(b.clone())?),
                };
                let book = parse_book(&store, &hint, override_opf.as_deref(), is_bytes)?;
                let sidebar_html = {
                    let mut index: HashMap<String, usize> = HashMap::new();
                    for (i, sp) in book.spines.iter().enumerate() {
                        index.insert(sp.clone(), i);
                    }
                    let snap = PreviewSnapshot {
                        spines: book.spines.clone(),
                        spine_index: index,
                        renditions: book.renditions.clone(),
                        current_rendition: book.rendition_index,
                        ..Default::default()
                    };
                    let t = Instant::now();
                    let html = build_toc_sidebar_html(&store, &book.toc, &snap);
                    tlog("worker sidebar build", t);
                    html
                };
                Ok(ParseOutcome { book, store, source, hint, is_bytes, sidebar_html })
            })()))
            .unwrap_or_else(|payload| Err(format!("解析时发生内部错误：{}", panic_message(payload))));
            tlog("worker parse_book", t_parse);
            nlog!(
                "parse worker done gen={gen} ok={} err={:?}",
                result.is_ok(),
                result.as_ref().err()
            );
            let _ = events.send(WorkerEvent::ParseDone { gen, chapter, result });
        });
    }

    fn finish_parse(&mut self, ui: &AppWindow, gen: u64, chapter: usize, result: Result<ParseOutcome, String>) {
        nlog!("finish_parse gen={gen} current={} ok={} chapter={chapter}", self.book_gen, result.is_ok());
        if gen != self.book_gen {
            nlog!("finish_parse stale, ignored");
            return; // stale: busy untouched
        }
        self.busy_parse = false;
        self.refresh_busy(ui);
        match result {
            Err(e) => self.error(ui, &e),
            Ok(outcome) => self.apply_book(ui, outcome, chapter),
        }
    }

    fn apply_book(&mut self, ui: &AppWindow, outcome: ParseOutcome, start_chapter: usize) {
        let ParseOutcome { book, store, source, hint, is_bytes, sidebar_html } = outcome;
        nlog!(
            "apply_book title={:?} spines={} renditions={} start_chapter={start_chapter}",
            book.title, book.spines.len(), book.renditions.len()
        );
        self.store = Some(store.clone());
        http::set_store(&self.shared_store, Some(store.clone()));
        self.source = Some(source.clone());
        self.source_hint = hint.clone();
        self.source_is_bytes = is_bytes;
        self.book_path = match &source {
            BookSource::Path(p) => p.to_string_lossy().into_owned(),
            BookSource::Bytes(_) => hint.clone(),
        };
        self.title = book.title.clone();
        self.toc_rel_dir = book.toc_rel_dir.clone();
        self.spines = book.spines.clone();
        self.html_paths = book.html_paths.clone();
        self.toc = book.toc.clone();
        self.renditions = book.renditions.clone();
        self.rendition_titles = book.renditions.iter().map(|r| r.title.clone()).collect();
        self.current_rendition = book.rendition_index;
        self.spine_index.clear();
        for (i, s) in self.spines.iter().enumerate() {
            self.spine_index.insert(s.clone(), i); // last duplicate wins
        }
        self.current_chapter = 0;
        self.slice = None;
        self.slice_id += 1;
        self.rendered.clear();
        self.rendered_bytes.clear();
        self.current_page = 1;
        self.page_name.clear();
        self.toc_expanded.clear();
        self.rebuild_toc_rows(ui);

        ui.set_book_title(self.title.clone().into());
        ui.set_window_title(window_title_for(&self.title).into());
        ui.set_chrome_visible(true);
        self.last_chrome_activity = Instant::now();
        let titles: Vec<slint::SharedString> = self.rendition_titles.iter().map(|t| t.clone().into()).collect();
        ui.set_rendition_titles(slint::ModelRc::new(slint::VecModel::from(titles)));
        ui.set_current_rendition(book.rendition_index as i32);
        self.sync_center_label(ui);

        // Browser sidebar HTML was built on the parse worker.
        self.toc_sidebar_html = sidebar_html;

        // Rendition auto-picker (renditionsChanged), then fileLoaded reset.
        self.rendition_picker_on_change(ui);
        self.suppress_rendition_picker = false;

        let start = start_chapter.min(self.spines.len().saturating_sub(1));
        self.load_page_by_index(ui, start);
        self.applied_books += 1;
        self.push_snapshot();
    }

    fn rendition_picker_on_change(&mut self, ui: &AppWindow) {
        if self.suppress_rendition_picker || self.rendition_titles.len() < 2 {
            return;
        }
        let key = self.book_key();
        if self.rendition_auto_path == key {
            return;
        }
        match self.settings.saved_rendition(&key) {
            Some(i) if i > 0 && i != self.current_rendition && i < self.rendition_titles.len() => {
                self.rendition_auto_path = key;
                self.suppress_rendition_picker = true;
                self.open_rendition(ui, i);
            }
            None => {
                self.rendition_auto_path = key;
                ui.set_show_rendition_dialog(true);
            }
            Some(_) => {
                self.rendition_auto_path = key;
            }
        }
    }

    fn open_rendition(&mut self, ui: &AppWindow, index: usize) {
        if index >= self.renditions.len() || index == self.current_rendition || self.book_path.is_empty() {
            return;
        }
        let Some(source) = self.source.clone() else { return };
        let opf = self.renditions[index].opf_rel.clone();
        let chapter = self.current_chapter;
        let hint = self.source_hint.clone();
        let is_bytes = self.source_is_bytes;
        self.start_parse(ui, source, hint, Some(opf), chapter, is_bytes);
    }

    fn rendition_chosen(&mut self, ui: &AppWindow, index: usize) {
        self.suppress_rendition_picker = true;
        let key = self.book_key();
        self.rendition_auto_path = key.clone();
        self.settings.remember_rendition(&key, index);
        self.save_settings();
        ui.set_show_rendition_dialog(false);
        self.open_rendition(ui, index);
    }

    // -- chapter loading -----------------------------------------------------

    fn load_page_by_index(&mut self, ui: &AppWindow, index: usize) {
        if index >= self.spines.len() {
            return;
        }
        let rel = self.spines[index].clone();
        self.load_page(ui, &rel);
    }

    /// Chapter index for a whole-book progress value.
    fn chapter_for(&self, progress: f32) -> usize {
        ((progress.clamp(0.0, 1.0) * self.spines.len() as f32).floor() as usize)
            .min(self.spines.len().saturating_sub(1))
    }

    /// Page inside the current chapter for a whole-book progress value.
    fn page_for(&self, progress: f32) -> usize {
        let chapter = self.chapter_for(progress);
        let pages = self.page_count().max(1);
        let frac = progress.clamp(0.0, 1.0) * self.spines.len() as f32 - chapter as f32;
        (1 + ((frac.max(0.0) * pages as f32) as usize).min(pages - 1)).min(pages)
    }

    fn flip_to_page(&mut self, ui: &AppWindow, dest: usize) {
        if dest < 1 || dest > self.page_count() || dest == self.current_page {
            return;
        }
        if self.flip.is_some() {
            self.finish_flip(ui);
        }
        self.start_flip(ui, dest, if dest > self.current_page { 1 } else { -1 });
    }

    /// Jump to a whole-book position from the footer progress slider.
    fn seek_to(&mut self, ui: &AppWindow, progress: f32) {
        if self.spines.is_empty() {
            return;
        }
        self.chrome_activity(ui);
        self.scrubbing = false;
        self.scrub_dir = 0;
        self.refresh_busy(ui);
        ui.set_page_shift(0.0);
        ui.set_page_opacity(1.0);
        let index = self.chapter_for(progress);
        if index == self.current_chapter {
            // Same chapter: animate to the matching page instead of a no-op.
            self.flip_to_page(ui, self.page_for(progress));
            return;
        }
        self.jump_to_last = false;
        self.load_page_by_index(ui, index);
    }

    fn scrub_start(&mut self, ui: &AppWindow) {
        nlog!("scrub start");
        self.scrubbing = true;
        self.scrub_dir = 0;
        // Allow the first chase step immediately.
        self.scrub_last_load = Instant::now() - Duration::from_millis(250);
        self.chrome_activity(ui);
        self.refresh_busy(ui);
    }

    fn scrub_to(&mut self, ui: &AppWindow, progress: f32) {
        self.scrub_target = progress.clamp(0.0, 1.0);
        self.scrub_chase(ui);
    }

    /// While dragging the slider, move the reader towards the finger at a
    /// bounded rate: real page flips inside a chapter, chapter loads across
    /// chapters (with a short slide-in when the new page arrives).
    fn scrub_chase(&mut self, ui: &AppWindow) {
        if !self.scrubbing || self.busy_slice || self.spines.is_empty() {
            return;
        }
        if self.scrub_last_load.elapsed() < Duration::from_millis(150) {
            return;
        }
        let chapter = self.chapter_for(self.scrub_target);
        if chapter == self.current_chapter {
            let dest = self.page_for(self.scrub_target);
            if dest != self.current_page {
                self.scrub_last_load = Instant::now();
                self.flip_to_page(ui, dest);
            }
            return;
        }
        self.scrub_last_load = Instant::now();
        self.scrub_dir = if chapter > self.current_chapter { 1 } else { -1 };
        if self.flip.is_some() {
            self.finish_flip(ui);
        }
        // Slide the outgoing page towards the turn direction; finish_slicing
        // animates the new page back into place.
        ui.set_page_shift(if self.scrub_dir > 0 { 40.0 } else { -40.0 });
        ui.set_page_opacity(0.35);
        self.load_page_by_index(ui, chapter);
    }

    fn set_current_chapter(&mut self, ui: &AppWindow, chapter: usize) {
        if self.current_chapter != chapter {
            self.current_chapter = chapter;
            self.remember_position();
            self.save_settings();
            self.push_snapshot();
            let _ = ui;
        }
    }

    fn load_page(&mut self, ui: &AppWindow, rel_path: &str) {
        let Some(store) = self.store.clone() else { return };
        if self.spines.is_empty() {
            return;
        }
        let rel = clean_rel_path(rel_path);
        nlog!(
            "load_page rel={rel:?} metrics={:?}",
            self.metrics.as_ref().map(|m| (m.width, m.height, m.font_px))
        );
        if !store.has_entry(&rel) {
            self.error(ui, &format!("章节不存在：{rel}"));
            return;
        }
        self.current_rel_dir = rel_dir(&rel);
        if let Some(&idx) = self.spine_index.get(&rel) {
            self.set_current_chapter(ui, idx);
        }
        self.current_chapter_rel = rel.clone();
        self.current_html = store.read_entry(&rel).map(|b| (*b).clone()).unwrap_or_default();
        // Any in-flight flip belongs to the previous chapter.
        if self.flip.is_some() {
            self.finish_flip(ui);
        }
        self.start_slicing(ui);
        self.sync_center_label(ui);
    }

    fn start_slicing(&mut self, ui: &AppWindow) {
        if timing_enabled() {
            eprintln!("[timing] start_slicing: metrics={:?} html_bytes={}", self.metrics.as_ref().map(|m| (m.width, m.height)), self.current_html.len());
        }
        let Some(metrics) = self.metrics.clone() else {
            // Metrics not known yet: stay busy until they arrive (the poll
            // timer applies them and re-enters here).
            if !self.current_html.is_empty() {
                self.busy_slice = true;
                self.refresh_busy(ui);
            }
            return;
        };
        if self.current_html.is_empty() || metrics.width <= 0.0 || metrics.height <= 0.0 || metrics.font_px <= 0.0 {
            self.busy_slice = false;
            self.refresh_busy(ui);
            return;
        }
        let Some(store) = self.store.clone() else { return };
        self.slice_gen += 1;
        let gen = self.slice_gen;
        nlog!("slice start gen={gen} html_bytes={}", self.current_html.len());
        self.busy_slice = true;
        self.refresh_busy(ui);
        let html = self.current_html.clone();
        let rel = self.current_chapter_rel.clone();
        let engine = self.engine.clone();
        let events = self.events.clone();
        let scale = Self::current_scale(ui);
        let dark = ui.get_dark();
        let render_key = (scale.to_bits(), dark);
        spawn_or_run(move || {
            let t_slice = Instant::now();
            // A panic in shaping must never leave busy_slice set forever (the
            // UI overlay then blocks every input - the "frozen" reader).
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                nlog!("slice worker waiting engine lock gen={gen}");
                let mut eng = engine.lock().unwrap_or_else(|e| e.into_inner());
                nlog!("slice worker locked gen={gen}");
                let t_pag = Instant::now();
                let result = paginate_chapter(&mut eng, &store, &rel, &html, &metrics);
                tlog("worker paginate_only", t_pag);
                // Pre-render the pages a reader lands on first (first page,
                // jump target = last page, and page 2 for flips) so the UI
                // thread doesn't rasterise synchronously on open/turn.
                let colors = if dark { PageColors::dark() } else { PageColors::light() };
                let mut rendered: HashMap<usize, Arc<(u32, u32, Vec<u8>)>> = HashMap::new();
                if !result.pages.is_empty() {
                    let mut idxs = vec![0usize, result.pages.len() - 1];
                    if result.pages.len() > 1 {
                        idxs.push(1);
                    }
                    idxs.sort_unstable();
                    idxs.dedup();
                    for idx in idxs {
                        let r = render_page(&result.pages[idx], &mut eng, &store, scale, colors);
                        rendered.insert(idx, Arc::new((r.width, r.height, r.rgba)));
                    }
                }
                (result, rendered)
            }));
            match outcome {
                Ok((result, rendered)) => {
                    tlog(&format!("worker paginate+prerender {rel}"), t_slice);
                    nlog!("slice worker done gen={gen} rel={rel} pages={}", result.pages.len());
                    let _ = events.send(WorkerEvent::SliceDone { gen, rel, result, rendered, render_key });
                }
                Err(payload) => {
                    let message = panic_message(payload);
                    eprintln!("[nestread] slice worker PANIC gen={gen} rel={rel}: {message}");
                    let _ = events.send(WorkerEvent::SliceFailed { gen, rel, message });
                }
            }
        });
    }

    fn finish_slicing(
        &mut self,
        ui: &AppWindow,
        gen: u64,
        rel: &str,
        result: SliceResult,
        rendered: HashMap<usize, Arc<(u32, u32, Vec<u8>)>>,
        render_key: (u32, bool),
    ) {
        let t_finish = Instant::now();
        nlog!("finish_slicing gen={gen} current={} pages={}", self.slice_gen, result.pages.len());
        if gen != self.slice_gen {
            nlog!("finish_slicing stale, ignored");
            return;
        }
        self.busy_slice = false;
        self.refresh_busy(ui);
        self.finish_flip(ui);
        let old_count = self.page_count();
        let frac = if old_count > 1 {
            (self.current_page.saturating_sub(1)) as f32 / (old_count - 1) as f32
        } else {
            0.0
        };
        let same_chapter = rel == self.page_name;
        self.page_name = rel.to_string();
        let page_count = result.pages.len().max(1);
        self.slice = Some(result);
        self.slice_id += 1;
        self.rendered.clear();
        self.rendered_bytes = rendered;
        self.rendered_bytes_key = render_key;
        // Adopt the worker's scale/theme as current so page_image's
        // scale-change check doesn't immediately invalidate the cache.
        self.rendered_scale_bits = render_key.0;
        self.rendered_dark = render_key.1;

        if !self.pending_anchor.is_empty() {
            let dest = self
                .slice
                .as_ref()
                .and_then(|s| s.anchors.get(&self.pending_anchor).copied())
                .map(|i| i + 1)
                .unwrap_or(1);
            self.current_page = dest;
            self.pending_anchor.clear();
        } else if let Some((chapter, page)) = self.pending_restore_page.take() {
            // Resume where the reader left off; page counts may have changed
            // (different font size/device), so clamp below.
            self.current_page = if chapter == self.current_chapter { page } else { 1 };
        } else if self.jump_to_last {
            self.jump_to_last = false;
            self.current_page = page_count;
        } else if same_chapter {
            self.current_page = 1 + (frac * (page_count - 1) as f32).round() as usize;
        } else {
            self.current_page = 1;
        }
        self.current_page = self.current_page.clamp(1, page_count);
        self.render_current_page(ui);
        if self.scrubbing {
            ui.set_page_shift(0.0);
            ui.set_page_opacity(1.0);
            self.scrub_dir = 0;
        }
        tlog("finish_slicing total (UI thread)", t_finish);
        self.sync_center_label(ui);
        self.remember_position();
        self.save_settings_throttled();
    }

    // -- rendering -----------------------------------------------------------

    fn current_scale(ui: &AppWindow) -> f32 {
        (ui.window().scale_factor() as f32).clamp(0.5, 4.0)
    }

    fn image_from_bytes(width: u32, height: u32, rgba: &[u8]) -> slint::Image {
        let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
        for (dst, src) in buffer
            .make_mut_slice()
            .iter_mut()
            .zip(rgba.chunks_exact(4))
        {
            *dst = slint::Rgba8Pixel { r: src[0], g: src[1], b: src[2], a: src[3] };
        }
        slint::Image::from_rgba8(buffer)
    }

    fn page_image(&mut self, ui: &AppWindow, page_idx: usize) -> Option<slint::Image> {
        let scale = Self::current_scale(ui);
        let scale_bits = scale.to_bits();
        if self.rendered_scale_bits != scale_bits || self.rendered_dark != ui.get_dark() {
            self.rendered.clear();
            self.rendered_bytes.clear();
            self.rendered_scale_bits = scale_bits;
            self.rendered_dark = ui.get_dark();
        }
        if self.rendered_bytes_key != (scale_bits, ui.get_dark()) {
            self.rendered_bytes.clear();
        }
        // Bound the page caches: hold-to-repeat can walk a whole chapter in
        // seconds and every cached page is a full-screen RGBA bitmap.
        const PAGE_CACHE_MAX: usize = 12;
        if self.rendered.len() > PAGE_CACHE_MAX {
            self.rendered.clear();
        }
        if self.rendered_bytes.len() > PAGE_CACHE_MAX {
            self.rendered_bytes.clear();
        }
        if let Some(img) = self.rendered.get(&page_idx) {
            return Some(img.clone());
        }
        nlog!("page_image miss idx={page_idx} cached={}", self.rendered.len());
        if let Some(bytes) = self.rendered_bytes.get(&page_idx).cloned() {
            let (w, h, rgba) = &*bytes;
            let img = Self::image_from_bytes(*w, *h, rgba);
            self.rendered.insert(page_idx, img.clone());
            return Some(img);
        }
        let slice = self.slice.as_ref()?;
        let page = slice.pages.get(page_idx)?;
        let store = self.store.clone()?;
        let colors = if ui.get_dark() { PageColors::dark() } else { PageColors::light() };
        let t_render = Instant::now();
        let rendered = {
            nlog!("page_image waiting engine lock idx={page_idx}");
            let mut eng = self.engine.lock().unwrap_or_else(|e| e.into_inner());
            nlog!("page_image locked idx={page_idx}");
            render_page(page, &mut eng, &store, scale, colors)
        };
        tlog("render_page (UI thread)", t_render);
        let img = Self::image_from_bytes(rendered.width, rendered.height, &rendered.rgba);
        self.rendered_bytes.insert(
            page_idx,
            Arc::new((rendered.width, rendered.height, rendered.rgba)),
        );
        self.rendered_bytes_key = (scale_bits, ui.get_dark());
        self.rendered.insert(page_idx, img.clone());
        Some(img)
    }

    fn render_current_page(&mut self, ui: &AppWindow) {
        let idx = self.current_page.saturating_sub(1);
        match self.page_image(ui, idx) {
            Some(img) => ui.set_page_image(img),
            None => ui.set_page_image(slint::Image::default()),
        }
    }

    // -- page turns / flip ----------------------------------------------------

    fn start_flip(&mut self, ui: &AppWindow, dest_page: usize, dir: i32) {
        if self.flip.is_some() {
            return;
        }
        let count = self.page_count();
        if dest_page < 1 || dest_page > count || dest_page == self.current_page {
            return;
        }
        nlog!("start_flip from={} dest={dest_page} dir={dir}", self.current_page);
        let Some(front) = self.page_image(ui, self.current_page - 1) else { return };
        self.flip = Some(Flip { dir, started: Instant::now() });
        self.current_page = dest_page;
        self.render_current_page(ui);
        ui.set_flip_front_image(front);
        ui.set_flip_forward(dir > 0);
        ui.set_flipping(true);
        self.last_flip_at = Some(Instant::now());
        self.update_flip(ui);
        self.sync_center_label(ui);
        self.remember_position();
        self.save_settings_throttled();
    }

    fn update_flip(&mut self, ui: &AppWindow) {
        let Some(flip) = &self.flip else { return };
        let progress = (flip.started.elapsed().as_secs_f32() / FLIP_SECS).min(1.0);
        let text_w = self.metrics.as_ref().map(|m| m.width).unwrap_or(0.0);
        let factor = if progress < 0.5 {
            (progress * std::f32::consts::PI).cos().abs()
        } else {
            0.0
        };
        ui.set_flip_front_width(text_w * factor);
        ui.set_flip_shade_opacity(0.28 * (progress * std::f32::consts::PI).sin());
        let _ = flip.dir;
    }

    fn finish_flip(&mut self, ui: &AppWindow) {
        if self.flip.is_some() {
            self.flip = None;
            ui.set_flipping(false);
            ui.set_flip_front_width(0.0);
            ui.set_flip_shade_opacity(0.0);
        }
    }

    fn next_page(&mut self, ui: &AppWindow) {
        nlog!(
            "next_page page={}/{} chapter={}/{} flip={}",
            self.current_page, self.page_count(), self.current_chapter, self.spines.len(), self.flip.is_some()
        );
        // Interruptible flip: a new turn finishes the running animation
        // instantly (the destination page is already current) and starts
        // the next one, so fast repeated taps keep advancing.
        if self.flip.is_some() {
            self.finish_flip(ui);
        }
        if self.current_page < self.page_count() && self.slice.is_some() {
            let d = self.current_page + 1;
            self.start_flip(ui, d, 1);
        } else if self.current_chapter + 1 < self.spines.len() {
            let n = self.current_chapter + 1;
            self.load_page_by_index(ui, n);
        }
    }

    /// Footer turn button held down: turn one page immediately, then keep
    /// advancing every 50 ms until released. A chapter load in flight pauses
    /// the repeat instead of restarting the slice.
    fn page_repeat_start(&mut self, ui: &AppWindow, dir: i32) {
        self.repeat_dir = dir;
        if dir > 0 {
            self.next_page(ui);
        } else {
            self.prev_page(ui);
        }
    }

    fn page_repeat_stop(&mut self) {
        self.repeat_dir = 0;
    }

    /// Driven by a 50 ms timer while a footer turn button is held.
    fn page_repeat_tick(&mut self, ui: &AppWindow) {
        if self.repeat_dir == 0 || self.busy_slice {
            return;
        }
        if self.repeat_dir > 0 {
            self.next_page(ui);
        } else {
            self.prev_page(ui);
        }
    }

    fn prev_page(&mut self, ui: &AppWindow) {
        nlog!(
            "prev_page page={}/{} chapter={}/{} flip={}",
            self.current_page, self.page_count(), self.current_chapter, self.spines.len(), self.flip.is_some()
        );
        if self.flip.is_some() {
            self.finish_flip(ui);
        }
        if self.current_page > 1 && self.slice.is_some() {
            let d = self.current_page - 1;
            self.start_flip(ui, d, -1);
        } else if self.current_chapter > 0 {
            self.jump_to_last = true;
            let p = self.current_chapter - 1;
            self.load_page_by_index(ui, p);
        }
    }

    // -- links ---------------------------------------------------------------

    fn current_links(&self) -> Vec<nestread_core::layout::LinkRect> {
        self.slice
            .as_ref()
            .and_then(|s| s.pages.get(self.current_page - 1))
            .map(|p| p.links.clone())
            .unwrap_or_default()
    }

    fn link_at(&self, x: f32, y: f32) -> Option<String> {
        for link in self.current_links() {
            if x >= link.x && x < link.x + link.w && y >= link.y && y < link.y + link.h {
                return Some(link.href);
            }
        }
        None
    }

    fn load_link(&mut self, ui: &AppWindow, link: &str) {
        let (_p, frag) = split_fragment(link);
        self.pending_anchor = frag.unwrap_or_default();
        let Some(store) = self.store.clone() else { return };
        let spine_index = self.spine_index.clone();
        let resolution = resolve_chapter_link(
            link,
            &self.toc_rel_dir.clone(),
            &self.current_rel_dir.clone(),
            |r| store.has_entry(r),
            |r| spine_index.contains_key(r),
        );
        match resolution {
            LinkResolution::ReloadCurrent => {
                let rel = self.current_chapter_rel.clone();
                if !rel.is_empty() {
                    self.load_page(ui, &rel);
                }
            }
            LinkResolution::Chapter { rel, .. } => {
                self.load_page(ui, &rel);
            }
            LinkResolution::NoMatch => {}
        }
    }

    fn activate_link(&mut self, ui: &AppWindow, href: &str) {
        let lower = href.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || lower.starts_with("tel:")
        {
            platform::open_external(href);
            return;
        }
        let (file_part, frag) = split_fragment(href);
        if let Some(f) = &frag {
            if !f.is_empty() && file_part.is_empty() {
                if let Some(&dest) = self.slice.as_ref().and_then(|s| s.anchors.get(f)) {
                    self.finish_flip(ui);
                    let dest_page = dest + 1;
                    if dest_page != self.current_page {
                        let dir = if dest_page > self.current_page { 1 } else { -1 };
                        self.start_flip(ui, dest_page, dir);
                    }
                    self.pending_anchor.clear();
                    return;
                }
            }
        }
        self.load_link(ui, href);
    }

    // -- pointer / wheel ------------------------------------------------------

    fn page_press(&mut self, ui: &AppWindow, x: f32, y: f32) {
        nlog!("page_press x={x:.0} y={y:.0}");
        self.chrome_activity(ui);
        self.press = Some((x, y));
    }

    fn page_release(&mut self, ui: &AppWindow, x: f32, y: f32) {
        self.chrome_activity(ui);
        let Some((px, py)) = self.press.take() else { return };
        nlog!("page_release dx={:.0} dy={:.0}", x - px, y - py);
        let dx = x - px;
        let dy = y - py;
        let text_w = self.metrics.as_ref().map(|m| m.width).unwrap_or(0.0);
        let pad = if ui.get_compact() { 14.0 } else { 28.0 };
        let container_w = text_w + 2.0 * pad;
        let min_swipe = (container_w * 0.12).max(48.0);
        if dx.abs() >= min_swipe && dx.abs() > dy.abs() * 1.5 {
            if dx < 0.0 {
                self.next_page(ui);
            } else {
                self.prev_page(ui);
            }
            return;
        }
        if dx.hypot(dy) < 12.0 {
            self.page_tap(ui, x, y);
        }
    }

    fn page_tap(&mut self, ui: &AppWindow, x: f32, y: f32) {
        if let Some(href) = self.link_at(x, y) {
            self.activate_link(ui, &href);
            return;
        }
        let Some(m) = self.metrics.clone() else { return };
        let fx = x / m.width.max(1.0);
        let vy = y / m.height.max(1.0);
        nlog!("page_tap fx={fx:.2} vy={vy:.2}");
        if fx < 0.28 && vy > 0.08 && vy < 0.92 {
            self.prev_page(ui);
        } else if fx > 0.72 && vy > 0.08 && vy < 0.92 {
            self.next_page(ui);
        } else if vy > 0.3 && vy < 0.7 {
            let cur = ui.get_chrome_visible();
            ui.set_chrome_visible(!cur);
            self.last_chrome_activity = Instant::now();
        }
    }

    fn page_move(&mut self, ui: &AppWindow, x: f32, y: f32) {
        self.chrome_activity(ui);
        if self.press.is_some() || ui.get_compact() {
            ui.set_link_hovered(false);
            ui.set_link_tooltip("".into());
            return;
        }
        match self.link_at(x, y) {
            Some(href) => {
                ui.set_link_hovered(true);
                ui.set_link_tooltip(href.into());
                ui.set_link_tip_x(x);
                ui.set_link_tip_y(y);
            }
            None => {
                ui.set_link_hovered(false);
                ui.set_link_tooltip("".into());
            }
        }
    }

    fn wheel_turn(&mut self, ui: &AppWindow, next: bool) {
        self.chrome_activity(ui);
        if ui.get_show_toc()
            || ui.get_show_library()
            || ui.get_show_error_dialog()
            || ui.get_show_about_dialog()
            || ui.get_show_rendition_dialog()
        {
            return;
        }
        if let Some(last) = self.last_flip_at {
            if last.elapsed() < Duration::from_millis(180) {
                return;
            }
        }
        self.last_flip_at = Some(Instant::now());
        if next {
            self.next_page(ui);
        } else {
            self.prev_page(ui);
        }
    }

    // -- library ---------------------------------------------------------------

    fn load_folder(&mut self, ui: &AppWindow, dir: &str) {
        let dir = local_path(dir);
        if dir.is_empty() {
            return;
        }
        self.folder_gen += 1;
        let gen = self.folder_gen;
        self.busy_scan = true;
        self.refresh_busy(ui);
        let events = self.events.clone();
        let dir_owned = dir.clone();
        if timing_enabled() {
            eprintln!("[timing] load_folder start: {dir}");
        }
        spawn_or_run(move || {
            let t_scan = Instant::now();
            let entries = if dir_owned.starts_with("content://") {
                // Android SAF tree: walk DocumentsContract via JNI.
                platform::scan_content_tree(&dir_owned)
            } else {
                scan_folder_recursive(&dir_owned, 0, 2).children
            };
            tlog(&format!("worker scan_folder ({})", count_files(&entries)), t_scan);
            let _ = events.send(WorkerEvent::ScanDone { gen, entries });
        });
    }

    fn apply_library(&mut self, ui: &AppWindow, entries: Vec<LibraryEntry>) {
        let t_apply = Instant::now();
        self.library = entries;
        self.lib_expanded.clear();
        self.rebuild_library_rows(ui);
        let count = count_files(&self.library) as i32;
        ui.set_library_count(count);
        let t_panel = Instant::now();
        self.library_panel_html = build_library_panel_html(&self.library);
        tlog("apply_library panel html (UI thread)", t_panel);
        self.push_snapshot();
        tlog("apply_library total (UI thread)", t_apply);
    }

    // -- tree rows --------------------------------------------------------------

    fn rebuild_toc_rows(&self, ui: &AppWindow) {
        let mut rows: Vec<TocRow> = Vec::new();
        fn walk(entries: &[TocEntry], depth: i32, prefix: &str, expanded: &HashSet<String>, rows: &mut Vec<TocRow>) {
            for (i, e) in entries.iter().enumerate() {
                let key = if prefix.is_empty() { format!("{i}") } else { format!("{prefix}.{i}") };
                let has_children = !e.children.is_empty();
                let is_open = expanded.contains(&key);
                rows.push(TocRow {
                    title: e.title.clone().into(),
                    link: e.link.clone().into(),
                    depth,
                    has_children,
                    expanded: is_open,
                });
                if has_children && is_open {
                    walk(&e.children, depth + 1, &key, expanded, rows);
                }
            }
        }
        walk(&self.toc, 0, "", &self.toc_expanded, &mut rows);
        ui.set_toc_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    fn toc_row_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        fn walk(entries: &[TocEntry], prefix: &str, expanded: &HashSet<String>, keys: &mut Vec<String>) {
            for (i, e) in entries.iter().enumerate() {
                let key = if prefix.is_empty() { format!("{i}") } else { format!("{prefix}.{i}") };
                keys.push(key.clone());
                if !e.children.is_empty() && expanded.contains(&key) {
                    walk(&e.children, &key, expanded, keys);
                }
            }
        }
        walk(&self.toc, "", &self.toc_expanded, &mut keys);
        keys
    }

    fn expand_toc_depth2(&mut self) {
        self.toc_expanded.clear();
        fn walk(entries: &[TocEntry], depth: usize, prefix: &str, expanded: &mut HashSet<String>) {
            for (i, e) in entries.iter().enumerate() {
                let key = if prefix.is_empty() { format!("{i}") } else { format!("{prefix}.{i}") };
                if !e.children.is_empty() {
                    if depth <= 2 {
                        expanded.insert(key.clone());
                    }
                    walk(&e.children, depth + 1, &key, expanded);
                }
            }
        }
        walk(&self.toc, 0, "", &mut self.toc_expanded);
    }

    fn rebuild_library_rows(&self, ui: &AppWindow) {
        let mut rows: Vec<LibraryRow> = Vec::new();
        fn walk(entries: &[LibraryEntry], depth: i32, prefix: &str, expanded: &HashSet<String>, rows: &mut Vec<LibraryRow>) {
            for (i, e) in entries.iter().enumerate() {
                let key = if prefix.is_empty() { format!("{i}") } else { format!("{prefix}.{i}") };
                let has_children = e.is_dir && !e.children.is_empty();
                let is_open = expanded.contains(&key);
                rows.push(LibraryRow {
                    name: e.name.clone().into(),
                    path: e.path.clone().into(),
                    is_dir: e.is_dir,
                    depth,
                    has_children,
                    expanded: is_open,
                });
                if has_children && is_open {
                    walk(&e.children, depth + 1, &key, expanded, rows);
                }
            }
        }
        walk(&self.library, 0, "", &self.lib_expanded, &mut rows);
        ui.set_library_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    }

    fn library_row_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        fn walk(entries: &[LibraryEntry], prefix: &str, expanded: &HashSet<String>, keys: &mut Vec<String>) {
            for (i, e) in entries.iter().enumerate() {
                let key = if prefix.is_empty() { format!("{i}") } else { format!("{prefix}.{i}") };
                keys.push(key.clone());
                if e.is_dir && !e.children.is_empty() && expanded.contains(&key) {
                    walk(&e.children, &key, expanded, keys);
                }
            }
        }
        walk(&self.library, "", &self.lib_expanded, &mut keys);
        keys
    }

    // -- font / theme ------------------------------------------------------------

    fn apply_font(&mut self, ui: &AppWindow, delta: i32) {
        let fs = self.settings.adjust_font(delta);
        self.save_settings();
        ui.set_toc_font_size(fs.saturating_sub(2).max(14));
        // Re-report current metrics with the new font (debounced like QML's
        // 250 ms metrics timer).
        if let Some(m) = &self.metrics {
            self.pending_metrics = Some((m.width, m.height, Instant::now()));
        }
    }

    fn toggle_dark(&mut self, ui: &AppWindow) {
        self.settings.dark = !self.settings.dark;
        self.save_settings();
        ui.set_dark(self.settings.dark);
        self.rendered.clear();
        self.render_current_page(ui);
    }

    fn toggle_fullscreen(&mut self, ui: &AppWindow) {
        self.fullscreen = !self.fullscreen;
        let _ = ui.window().set_fullscreen(self.fullscreen);
    }

    // -- keyboard ------------------------------------------------------------------

    fn key_event(&mut self, ui: &AppWindow, text: &str) -> bool {
        // Slint delivers special keys as single private-use/control chars
        // (i-slint-common key_codes): ESC=\u{1b}, Backspace=\u{8},
        // arrows=\u{F700}..F703, Home=\u{F729}, End=\u{F72B},
        // PageUp=\u{F72C}, PageDown=\u{F72D}, Space=\u{20}.
        let ks = text;
        // Layered close: error -> about -> rendition -> toc -> library ->
        // flip -> chrome -> unhandled.
        if ks == "\u{1b}" || ks == "\u{8}" {
            if ui.get_show_error_dialog() {
                ui.set_show_error_dialog(false);
                return true;
            }
            if ui.get_show_about_dialog() {
                ui.set_show_about_dialog(false);
                return true;
            }
            if ui.get_show_rendition_dialog() {
                ui.set_show_rendition_dialog(false);
                return true;
            }
            if ui.get_show_toc() {
                ui.set_show_toc(false);
                return true;
            }
            if ui.get_show_library() {
                ui.set_show_library(false);
                return true;
            }
            if self.flip.is_some() {
                self.finish_flip(ui);
                return true;
            }
            if ui.get_compact() && !ui.get_chrome_visible() {
                ui.set_chrome_visible(true);
                return true;
            }
            return false;
        }
        if ks == "\u{F702}" || ks == "\u{F700}" || ks == "\u{F72C}" {
            self.prev_page(ui);
            return true;
        }
        if ks == "\u{F703}" || ks == "\u{F701}" || ks == "\u{F72D}" {
            self.next_page(ui);
            return true;
        }
        if ks == "\u{F729}" {
            self.load_page_by_index(ui, 0);
            return true;
        }
        if ks == "\u{F72B}" {
            if !self.spines.is_empty() {
                let last = self.spines.len() - 1;
                self.load_page_by_index(ui, last);
            }
            return true;
        }
        if text == " " {
            self.next_page(ui);
            return true;
        }
        let lower = text.to_ascii_lowercase();
        match lower.as_str() {
            "f" => {
                self.toggle_fullscreen(ui);
                true
            }
            "c" => {
                self.toggle_toc(ui);
                true
            }
            "b" => {
                self.toggle_library(ui);
                true
            }
            "o" => {
                self.open_file_action(ui);
                true
            }
            "+" | "=" => {
                self.apply_font(ui, 2);
                true
            }
            "-" => {
                self.apply_font(ui, -2);
                true
            }
            "q" => {
                let _ = slint::quit_event_loop();
                true
            }
            _ => false,
        }
    }

    fn toggle_toc(&mut self, ui: &AppWindow) {
        if ui.get_show_toc() {
            ui.set_show_toc(false);
        } else {
            // Stack pages are mutually exclusive: one replaces the reading
            // view at a time.
            ui.set_show_library(false);
            self.expand_toc_depth2();
            self.rebuild_toc_rows(ui);
            ui.set_show_toc(true);
            self.chrome_activity(ui);
        }
    }

    fn toggle_library(&mut self, ui: &AppWindow) {
        if ui.get_show_library() {
            ui.set_show_library(false);
        } else {
            ui.set_show_toc(false);
            ui.set_show_library(true);
            self.chrome_activity(ui);
        }
    }

    // -- dialogs / pickers -----------------------------------------------------------

    fn open_file_action(&mut self, ui: &AppWindow) {
        #[cfg(target_arch = "wasm32")]
        {
            let events = self.events.clone();
            platform::pick_file_bytes(move |name, bytes| {
                let _ = events.send(WorkerEvent::WasmPicked { name, bytes });
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            // Run the blocking native dialog on its own thread: a blocking
            // GTK/portal dialog inside the Slint event-loop callback can
            // deadlock the UI thread (nested Wayland/glib dispatch), which
            // presents as a hard freeze when picking a file/folder.
            if self.dialog_open {
                return;
            }
            self.dialog_open = true;
            let initial = if !self.settings.last_folder.is_empty() {
                Some(self.settings.last_folder.clone())
            } else {
                platform::downloads_dir().map(|p| p.to_string_lossy().into_owned())
            };
            let events = self.events.clone();
            std::thread::spawn(move || {
                let t_pick = Instant::now();
                let picked = platform::pick_file(initial.as_deref());
                tlog("pick_file dialog (worker thread)", t_pick);
                let _ = events.send(WorkerEvent::PickedFile(picked));
            });
            let _ = ui;
        }
    }

    fn open_folder_action(&mut self, ui: &AppWindow) {
        eprintln!("NESTREADDBG open_folder_action dialog_open={}", self.dialog_open);
        let _ = ui;
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let initial = if !self.settings.last_folder.is_empty() {
            Some(self.settings.last_folder.clone())
        } else {
            platform::downloads_dir().map(|p| p.to_string_lossy().into_owned())
        };
        let events = self.events.clone();
        std::thread::spawn(move || {
            let t_pick = Instant::now();
            let picked = platform::pick_folder(initial.as_deref());
            tlog("pick_folder dialog (worker thread)", t_pick);
            let _ = events.send(WorkerEvent::PickedFolder(picked));
        });
    }

    fn handle_event(&mut self, ui: &AppWindow, ev: WorkerEvent) {
        nlog!(
            "event {}",
            match &ev {
                WorkerEvent::ParseDone { gen, .. } => format!("ParseDone gen={gen}"),
                WorkerEvent::SliceDone { gen, .. } => format!("SliceDone gen={gen}"),
                WorkerEvent::ScanDone { gen, .. } => format!("ScanDone gen={gen}"),
                WorkerEvent::SliceFailed { gen, .. } => format!("SliceFailed gen={gen}"),
                WorkerEvent::Server(_) => "Server".to_string(),
                WorkerEvent::WasmPicked { .. } => "WasmPicked".to_string(),
                WorkerEvent::PickedFile(_) => "PickedFile".to_string(),
                WorkerEvent::PickedFolder(_) => "PickedFolder".to_string(),
            }
        );
        match ev {
            WorkerEvent::ParseDone { gen, chapter, result } => self.finish_parse(ui, gen, chapter, result),
            WorkerEvent::SliceDone { gen, rel, result, rendered, render_key } => {
                self.finish_slicing(ui, gen, &rel, result, rendered, render_key)
            }
            WorkerEvent::SliceFailed { gen, rel, message } => {
                nlog!("SliceFailed gen={gen} rel={rel} message={message:?}");
                if gen == self.slice_gen {
                    self.busy_slice = false;
                    self.refresh_busy(ui);
                    self.error(ui, &format!("本章排版失败：{message}"));
                }
            }
            WorkerEvent::ScanDone { gen, entries } => {
                if gen == self.folder_gen {
                    self.apply_library(ui, entries);
                    self.busy_scan = false;
                    self.refresh_busy(ui);
                }
            }
            WorkerEvent::Server(ServerEvent::OpenBook(path)) => {
                self.open_book_with_saved(ui, &path);
            }
            WorkerEvent::Server(ServerEvent::OpenRendition(i)) => {
                self.open_rendition(ui, i);
            }
            WorkerEvent::WasmPicked { name, bytes } => {
                self.open_book_bytes(ui, &name, bytes, 0);
            }
            WorkerEvent::PickedFile(picked) => {
                self.dialog_open = false;
                match picked {
                    Some(platform::PickedBook::Path(path)) => {
                        ui.set_show_library(false);
                        self.open_book_with_saved(ui, &path);
                    }
                    Some(platform::PickedBook::Bytes(name, bytes)) => {
                        ui.set_show_library(false);
                        self.open_book_bytes(ui, &name, bytes, 0);
                    }
                    None => {}
                }
            }
            WorkerEvent::PickedFolder(picked) => {
                self.dialog_open = false;
                if let Some(dir) = picked {
                    self.settings.last_folder = dir.clone();
                    self.save_settings();
                    self.load_folder(ui, &dir);
                }
            }
        }
    }

    fn apply_pending_metrics(&mut self, ui: &AppWindow) {
        let Some((w, h, at)) = self.pending_metrics else { return };
        if at.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.pending_metrics = None;
        let new_metrics = PageMetrics { width: w, height: h, font_px: self.settings.font_size as f32 };
        let unchanged = self.metrics.as_ref().map(|m| {
            (m.width - w).abs() < 0.5 && (m.height - h).abs() < 0.5 && m.font_px == new_metrics.font_px
        }).unwrap_or(false);
        if unchanged {
            return;
        }
        if timing_enabled() {
            eprintln!("[timing] metrics applied: {w}x{h} font={}", new_metrics.font_px);
        }
        self.metrics = Some(new_metrics);
        self.start_slicing(ui);
    }
}

/// Prepare CHANGES.md for the About dialog's StyledText renderer:
/// headings become bold lines (StyledText has no heading support),
/// horizontal rules are dropped, and a handful of symbols missing from
/// the embedded fallback font are replaced with safe equivalents.
fn escape_md_text(s: &str, out: &mut String) {
    for c in s.chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<') {
            out.push('\\');
        }
        out.push(c);
    }
}

/// Convert GitHub Flavored Markdown to the CommonMark subset Slint's
/// StyledText accepts (pulldown-cmark with ENABLE_GFM does the parsing;
/// unsupported constructs are rewritten: headings to bold paragraphs,
/// tables to separator-joined lines, block quotes to plain paragraphs,
/// rules dropped, images to alt text, footnotes to bracketed references).
fn gfm_to_styled_subset(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let opts = Options::ENABLE_GFM
        | Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut out = String::with_capacity(md.len());
    let mut list_stack: Vec<Option<u64>> = Vec::new();
    let mut link_stack: Vec<String> = Vec::new();
    let mut in_table_head = false;
    let mut cell_pos = 0usize;
    for event in Parser::new_ext(md, opts) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { .. } => out.push_str("**"),
                Tag::BlockQuote(_) => {}
                Tag::CodeBlock(_) => {}
                Tag::List(first) => list_stack.push(first),
                Tag::Item => {
                    let indent = "  ".repeat(list_stack.len().saturating_sub(1));
                    match list_stack.last_mut() {
                        Some(Some(n)) => {
                            out.push_str(&format!("{indent}{n}. "));
                            *n += 1;
                        }
                        _ => out.push_str(&format!("{indent}- ")),
                    }
                }
                Tag::FootnoteDefinition(name) => {
                    out.push_str(&format!("**[{name}]** "));
                }
                Tag::Table(_) => {}
                Tag::TableHead => {
                    in_table_head = true;
                    cell_pos = 0;
                }
                Tag::TableRow => {
                    cell_pos = 0;
                }
                Tag::TableCell => {
                    if cell_pos > 0 {
                        out.push_str(" · ");
                    }
                    cell_pos += 1;
                    if in_table_head {
                        out.push_str("**");
                    }
                }
                Tag::Emphasis => out.push('*'),
                Tag::Strong => out.push_str("**"),
                Tag::Strikethrough => out.push_str("~~"),
                Tag::Link { dest_url, .. } => {
                    out.push('[');
                    let dest = dest_url
                        .replace(')', "%29")
                        .replace(' ', "%20")
                        .replace('\n', "");
                    link_stack.push(dest);
                }
                Tag::Image { .. } => {}
                _ => {}
            },
            Event::End(tag) => match tag {
                pulldown_cmark::TagEnd::Paragraph => out.push_str("\n\n"),
                pulldown_cmark::TagEnd::Heading(_) => out.push_str("**\n\n"),
                pulldown_cmark::TagEnd::BlockQuote(_) => out.push_str("\n\n"),
                pulldown_cmark::TagEnd::CodeBlock => out.push_str("\n\n"),
                pulldown_cmark::TagEnd::List(_) => {
                    list_stack.pop();
                    out.push('\n');
                }
                pulldown_cmark::TagEnd::Item => out.push('\n'),
                pulldown_cmark::TagEnd::FootnoteDefinition => out.push_str("\n\n"),
                pulldown_cmark::TagEnd::Table => out.push('\n'),
                pulldown_cmark::TagEnd::TableHead => {
                    in_table_head = false;
                    out.push_str("\n\n");
                }
                pulldown_cmark::TagEnd::TableRow => out.push('\n'),
                pulldown_cmark::TagEnd::TableCell => {
                    if in_table_head {
                        out.push_str("**");
                    }
                }
                pulldown_cmark::TagEnd::Emphasis => out.push('*'),
                pulldown_cmark::TagEnd::Strong => out.push_str("**"),
                pulldown_cmark::TagEnd::Strikethrough => out.push_str("~~"),
                pulldown_cmark::TagEnd::Link => {
                    let dest = link_stack.pop().unwrap_or_default();
                    out.push_str("](");
                    out.push_str(&dest);
                    out.push(')');
                }
                pulldown_cmark::TagEnd::Image => {}
                _ => {}
            },
            Event::Text(text) => escape_md_text(&text, &mut out),
            Event::Code(text) => {
                out.push('`');
                out.push_str(&text.replace('`', "'"));
                out.push('`');
            }
            Event::InlineMath(text) | Event::DisplayMath(text) => {
                out.push_str(&text.replace('`', "'"));
            }
            Event::Html(_) | Event::InlineHtml(_) => {}
            Event::SoftBreak => out.push(' '),
            Event::HardBreak => out.push_str("  \n"),
            Event::Rule => out.push_str("\n\n"),
            Event::FootnoteReference(name) => {
                out.push_str(&format!("[{name}]"));
            }
            Event::TaskListMarker(checked) => {
                out.push_str(if checked { "[x] " } else { "[ ] " });
            }
        }
    }
    out
}

/// OS window title text. Some window managers (GNOME/Mutter server-side
/// decorations) render the title with a font stack lacking CJK glyphs, so
/// a Chinese book title shows as tofu boxes in the title bar even though
/// the string itself is correct UTF-8. Keep the book name in the OS title
/// only when it is ASCII/Latin-1 safe; the in-app header always shows the
/// full title.
fn window_title_for(book_title: &str) -> String {
    // Non-Linux title bars (Windows/macOS) render CJK with system fonts, so
    // keep the full title there; sanitize only where SSD tofu was observed.
    #[cfg(not(target_os = "linux"))]
    {
        if book_title.is_empty() {
            return "NestRead".to_string();
        }
        return format!("{book_title} — NestRead");
    }
    #[allow(unreachable_code)]
    let safe = !book_title.is_empty()
        && book_title
            .chars()
            .all(|c| (' '..='\u{7e}').contains(&c) || ('\u{a0}'..='\u{ff}').contains(&c) || matches!(c, '—' | '–' | '‘' | '’' | '“' | '”'));
    if safe {
        format!("{book_title} — NestRead")
    } else {
        "NestRead".to_string()
    }
}

fn about_markdown() -> String {
    let changes = include_str!("../../../../CHANGES.md");
    let raw = format!(
        "{}{}",
        ABOUT_HEADER.replace("{version}", env!("CARGO_PKG_VERSION")),
        changes
    );
    let mut converted = gfm_to_styled_subset(&raw);
    // Symbols missing from the embedded fallback font (Droid Sans Fallback
    // has no Latin/symbols; system-font fallback usually covers these, but
    // replace the handful that are missing almost everywhere).
    for (from, to) in [
        ('\u{2212}', "-"),
        ('\u{2610}', "[ ]"),
        ('\u{2611}', "[x]"),
        ('\u{2612}', "[x]"),
        ('\u{263e}', ""),
        ('\u{26f6}', ""),
    ] {
        converted = converted.replace(from, to);
    }
    converted
}

fn about_styled_text() -> slint::StyledText {
    let md = about_markdown();
    match slint::StyledText::from_markdown(&md) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("NESTREADDBG from_markdown failed: {e:?}");
            slint::StyledText::from_plain_text(&md)
        }
    }
}

pub fn run() {
    let ui = AppWindow::new().expect("failed to create window");
    // Desktop initial window size (mobile platforms always fill the screen;
    // declaring width/height in .slint would fight the backend's real size).
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = ui
            .window()
            .set_size(slint::PhysicalSize::new(1280, 800));
    }

    let (tx, rx) = channel::<WorkerEvent>();
    let shared_store = http::new_shared_store();
    let shared_snap = http::new_shared_snapshot();
    let state = Rc::new(RefCell::new(Reader::new(tx.clone(), shared_store.clone(), shared_snap.clone())));
    let rx = Rc::new(RefCell::new(rx));

    // Initial property values from settings.
    {
        let st = state.borrow();
        ui.set_dark(st.settings.dark);
        ui.set_toc_font_size(st.settings.font_size.saturating_sub(2).max(14));
        ui.set_is_mobile(platform::is_mobile_os());
        ui.set_no_frame_desktop(cfg!(target_os = "linux"));
        // Safe-area insets come from Slint's Window.safe-area-insets
        // (populated by the platform backend, e.g. Android window insets).
        ui.set_library_hint(if platform::is_mobile_os() {
            "书库为空：用下方「选择文件夹…」选择含 EPUB 的文件夹（如 Download），或用「打开文件…」选择单个文件。"
        } else {
            "书库为空：用下方按钮选择文件夹或单个 EPUB 文件。"
        }.into());
    }
    ui.set_about_text(about_styled_text());

    // Initial (desktop) window size is declared in .slint.

    // Browser preview server (not on wasm).
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (stx, srx) = std::sync::mpsc::channel::<ServerEvent>();
        let events_tx = tx.clone();
        std::thread::spawn(move || {
            for ev in srx {
                let _ = events_tx.send(WorkerEvent::Server(ev));
            }
        });
        if let Some(url) = http::start_server(shared_store.clone(), shared_snap.clone(), stx) {
            eprintln!("NestRead browser preview: {url}");
            ui.set_server_url(url.into());
        }
    }

    // Wire callbacks.
    // page-press/release/move
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_page_press(move |x, y| {
            let ui = weak.unwrap();
            st.borrow_mut().page_press(&ui, x, y);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_page_release(move |x, y| {
            let ui = weak.unwrap();
            st.borrow_mut().page_release(&ui, x, y);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_page_move(move |x, y| {
            let ui = weak.unwrap();
            st.borrow_mut().page_move(&ui, x, y);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_chrome_activity(move || {
            let ui = weak.unwrap();
            st.borrow_mut().chrome_activity(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_seek_to(move |progress| {
            let ui = weak.unwrap();
            st.borrow_mut().seek_to(&ui, progress);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_scrub_start(move || {
            let ui = weak.unwrap();
            st.borrow_mut().scrub_start(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_scrub_to(move |progress| {
            let ui = weak.unwrap();
            st.borrow_mut().scrub_to(&ui, progress);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_wheel_turn(move |next| {
            let ui = weak.unwrap();
            st.borrow_mut().wheel_turn(&ui, next);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_key_event(move |text| {
            let ui = weak.unwrap();
            st.borrow_mut().key_event(&ui, &text)
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_prev_page(move || {
            let ui = weak.unwrap();
            st.borrow_mut().prev_page(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_next_page(move || {
            let ui = weak.unwrap();
            st.borrow_mut().next_page(&ui);
        });
    }
    {
        let repeat_timer = Rc::new(slint::Timer::default());
        let weak = ui.as_weak();
        let st = state.clone();
        let timer = repeat_timer.clone();
        ui.on_start_page_repeat(move |dir| {
            let ui = weak.unwrap();
            st.borrow_mut().page_repeat_start(&ui, dir);
            let weak = ui.as_weak();
            let st = st.clone();
            // 50 ms per page while held (fast-forward flip).
            timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
                let Some(ui) = weak.upgrade() else { return };
                st.borrow_mut().page_repeat_tick(&ui);
            });
        });
        let st = state.clone();
        let timer = repeat_timer;
        ui.on_stop_page_repeat(move || {
            timer.stop();
            st.borrow_mut().page_repeat_stop();
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_font_inc(move || {
            let ui = weak.unwrap();
            st.borrow_mut().apply_font(&ui, 2);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_font_dec(move || {
            let ui = weak.unwrap();
            st.borrow_mut().apply_font(&ui, -2);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_dark(move || {
            let ui = weak.unwrap();
            st.borrow_mut().toggle_dark(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_fullscreen(move || {
            let ui = weak.unwrap();
            st.borrow_mut().toggle_fullscreen(&ui);
        });
    }
    // About is a pure-UI dialog: the header button calls root.open-about().
    {
        let weak = ui.as_weak();
        ui.on_open_about(move || {
            let ui = weak.unwrap();
            ui.set_show_about_dialog(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_open_renditions(move || {
            let ui = weak.unwrap();
            ui.set_show_rendition_dialog(true);
        });
    }
    {
        ui.on_about_link(move |link: slint::SharedString| {
            platform::open_external(&link);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_rendition_chosen(move |idx| {
            let ui = weak.unwrap();
            st.borrow_mut().rendition_chosen(&ui, idx as usize);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_open_file(move || {
            let ui = weak.unwrap();
            st.borrow_mut().open_file_action(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_open_folder(move || {
            let ui = weak.unwrap();
            st.borrow_mut().open_folder_action(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_server_clicked(move || {
            let ui = weak.unwrap();
            let url: String = ui.get_server_url().to_string();
            if !url.is_empty() {
                platform::open_external(&url);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_toc(move || {
            let ui = weak.unwrap();
            st.borrow_mut().toggle_toc(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toggle_library(move || {
            let ui = weak.unwrap();
            st.borrow_mut().toggle_library(&ui);
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toc_toggle(move |idx| {
            let ui = weak.unwrap();
            let mut st = st.borrow_mut();
            let keys = st.toc_row_keys();
            if let Some(key) = keys.get(idx as usize).cloned() {
                if st.toc_expanded.contains(&key) {
                    st.toc_expanded.remove(&key);
                } else {
                    st.toc_expanded.insert(key);
                }
                st.rebuild_toc_rows(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_toc_activate(move |link| {
            let ui = weak.unwrap();
            let mut st = st.borrow_mut();
            ui.set_show_toc(false);
            if !link.is_empty() {
                st.load_link(&ui, &link);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_library_toggle(move |idx| {
            let ui = weak.unwrap();
            let mut st = st.borrow_mut();
            let keys = st.library_row_keys();
            if let Some(key) = keys.get(idx as usize).cloned() {
                if st.lib_expanded.contains(&key) {
                    st.lib_expanded.remove(&key);
                } else {
                    st.lib_expanded.insert(key);
                }
                st.rebuild_library_rows(&ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let st = state.clone();
        ui.on_library_activate(move |path| {
            let ui = weak.unwrap();
            let mut st = st.borrow_mut();
            ui.set_show_library(false);
            st.open_book_with_saved(&ui, &path);
        });
    }
    // Poll timer: worker events, flip animation, metrics debounce, scale.
    {
        let weak = ui.as_weak();
        let st = state.clone();
        let rx = rx.clone();
        let mut first_tick = true;
        let mut tick: u64 = 0;
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(30), move || {
            let Some(ui) = weak.upgrade() else { return };
            if first_tick {
                first_tick = false;
                // Ensure the very first frame is presented (some Android
                // backends don't draw until the first invalidation).
                ui.window().request_redraw();
            }
            let mut st = st.borrow_mut();
            loop {
                let ev = {
                    let guard = rx.borrow();
                    guard.try_recv()
                };
                match ev {
                    Ok(ev) => st.handle_event(&ui, ev),
                    Err(_) => break,
                }
            }
            if st.flip.is_some() {
                if st.flip.as_ref().map(|f| f.started.elapsed().as_secs_f32() >= FLIP_SECS).unwrap_or(false) {
                    st.finish_flip(&ui);
                } else {
                    st.update_flip(&ui);
                }
            }
            // Synthesise debounced viewport reports from the live layout size.
            let (cw, ch) = (ui.get_content_w(), ui.get_content_h());
            if cw > 0.0 && ch > 0.0 {
                let changed = match st.last_seen_size {
                    Some((lw, lh)) => (lw - cw).abs() >= 0.5 || (lh - ch).abs() >= 0.5,
                    None => true,
                };
                if changed {
                    st.last_seen_size = Some((cw, ch));
                    st.pending_metrics = Some((cw, ch, Instant::now()));
                    if timing_enabled() {
                        eprintln!("[timing] size seen {cw}x{ch} (debounce restart)");
                    }
                }
            }
            st.apply_pending_metrics(&ui);
            st.scrub_chase(&ui);
            st.maybe_autohide_chrome(&ui);
            // Re-render if the pixel scale changed (monitor move / zoom).
            let scale_bits = Reader::current_scale(&ui).to_bits();
            if st.rendered_scale_bits != 0 && st.rendered_scale_bits != scale_bits {
                st.rendered.clear();
                st.render_current_page(&ui);
            }
            tick += 1;
            // One-second heartbeat: if the UI thread hangs, this stops and
            // the last line names the state it was in.
            if tick % 30 == 0 {
                nlog!(
                    "tick busy={} flip={} page={}/{} chapter={}/{} chrome={}",
                    st.busy, st.flip.is_some(), st.current_page, st.page_count(),
                    st.current_chapter, st.spines.len(), ui.get_chrome_visible()
                );
            }
        });
        std::mem::forget(timer);
    }
    // Startup restore: initial book (CLI arg / VIEW intent) else last book;
    // library folder else platform Downloads (desktop only).
    {
        let mut st = state.borrow_mut();
        if let Some((name, bytes)) = platform::take_initial_book_bytes() {
            st.open_book_bytes(&ui, &name, bytes, 0);
        }
        let initial = std::env::args().nth(1).unwrap_or_default();
        let initial = if initial.is_empty() {
            platform::initial_book_from_intent()
        } else {
            initial
        };
        if st.book_gen > 0 {
            // VIEW-intent bytes already started a parse above.
        } else if !initial.is_empty() {
            st.open_book_with_saved(&ui, &initial);
        } else if !st.settings.last_book.is_empty() && platform::file_exists(&st.settings.last_book.clone()) {
            let last = st.settings.last_book.clone();
            st.open_book_with_saved(&ui, &last);
        }
        if !st.settings.last_folder.is_empty() {
            let folder = st.settings.last_folder.clone();
            st.load_folder(&ui, &folder);
        } else if !platform::is_mobile_os() {
            if let Some(dl) = platform::downloads_dir() {
                let d = dl.to_string_lossy().into_owned();
                st.load_folder(&ui, &d);
            }
        }
        st.sync_center_label(&ui);
    }

    ui.run().expect("window run failed");
}

#[cfg(test)]
mod about_tests {
    #[test]
    fn gfm_converts_to_styled_subset() {
        let md = super::about_markdown();
        // No unsupported constructs remain for StyledText's parser.
        assert!(!md.lines().any(|l| l.trim_start().starts_with('#')), "heading left: {md:?}");
        assert!(!md.lines().any(|l| l.trim() == "---"), "hr left");
        // Bold (from headings/header) and list markers survived.
        assert!(md.contains("**NestRead**"), "header bold missing");
        assert!(md.contains("**0.3.0**") || md.contains("0.3.0"), "version heading missing");
        // The full conversion parses cleanly.
        assert!(slint::StyledText::from_markdown(&md).is_ok());
        // A table converts to separator lines, task markers are plain.
        let t = super::gfm_to_styled_subset("| A | B |\n|---|---|\n| 1 | 2 |\n\n- [x] done\n- [ ] todo\n");
        assert!(t.contains("**A**"), "table header not bold: {t:?}");
        assert!(t.contains("1 · 2"), "table row not joined: {t:?}");
        assert!(t.contains("[x] done") && t.contains("[ ] todo"), "task markers: {t:?}");
    }
}
