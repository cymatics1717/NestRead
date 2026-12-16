//! Localhost browser-preview server (tiny_http shell around
//! `nestread_core::preview::serve_path`). Bound to 127.0.0.1 on an ephemeral
//! port; never started on WebAssembly (a browser page cannot listen).

use std::net::TcpListener;
use std::sync::{mpsc::Sender, Arc, Mutex};

use nestread_core::preview::{serve_path, PreviewAction, PreviewSnapshot};
use nestread_core::store::BookStore;

#[derive(Debug, Clone)]
pub enum ServerEvent {
    OpenBook(String),
    OpenRendition(usize),
}

/// Snapshot cell swapped wholesale on book/chapter changes (cheap to clone
/// an `Arc` per request).
pub type SharedSnapshot = Arc<Mutex<Arc<PreviewSnapshot>>>;

pub fn new_shared_snapshot() -> SharedSnapshot {
    Arc::new(Mutex::new(Arc::new(PreviewSnapshot::default())))
}

pub fn set_snapshot(shared: &SharedSnapshot, snap: PreviewSnapshot) {
    *shared.lock().unwrap() = Arc::new(snap);
}

/// Current-book store cell, swapped on every successful book apply.
pub type SharedStore = Arc<Mutex<Option<Arc<BookStore>>>>;

pub fn new_shared_store() -> SharedStore {
    Arc::new(Mutex::new(None))
}

pub fn set_store(shared: &SharedStore, store: Option<Arc<BookStore>>) {
    *shared.lock().unwrap() = store;
}

/// Start the preview server thread; returns the base URL on success.
pub fn start_server(
    store: SharedStore,
    snap: SharedSnapshot,
    events: Sender<ServerEvent>,
) -> Option<String> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    let server = tiny_http::Server::from_listener(listener, None).ok()?;
    let url = format!("http://127.0.0.1:{port}/");
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let raw_url = request.url().to_string();
            let (path, query) = match raw_url.split_once('?') {
                Some((p, q)) => (p.to_string(), q.to_string()),
                None => (raw_url.clone(), String::new()),
            };
            let snapshot = snap.lock().unwrap().clone();
            let resp = match store.lock().unwrap().clone() {
                Some(current) => serve_path(&current, &snapshot, &path, &query),
                None => nestread_core::preview::PreviewResponse {
                    status: 404,
                    mime: "text/plain".to_string(),
                    body: Vec::new(),
                    action: PreviewAction::None,
                },
            };
            match &resp.action {
                PreviewAction::OpenBook(p) => {
                    let _ = events.send(ServerEvent::OpenBook(p.clone()));
                }
                PreviewAction::OpenRendition(i) => {
                    let _ = events.send(ServerEvent::OpenRendition(*i));
                }
                PreviewAction::None => {}
            }
            let header_ct = tiny_http::Header::from_bytes(&b"Content-Type"[..], resp.mime.as_bytes());
            let header_cc = tiny_http::Header::from_bytes(&b"Cache-Control"[..], &b"no-store"[..]);
            let header_pragma = tiny_http::Header::from_bytes(&b"Pragma"[..], &b"no-cache"[..]);
            let mut response = tiny_http::Response::from_data(resp.body)
                .with_status_code(resp.status as i32);
            if let Ok(h) = header_ct {
                response = response.with_header(h);
            }
            if let Ok(h) = header_cc {
                response = response.with_header(h);
            }
            if let Ok(h) = header_pragma {
                response = response.with_header(h);
            }
            let _ = request.respond(response);
        }
    });
    Some(url)
}
