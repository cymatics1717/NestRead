//! Lazy in-memory zip layer.
//!
//! Only the central directory is read at open time; entries are decompressed
//! on demand and kept in bounded LRU caches (64 MiB of entry bytes, 64 MiB of
//! decoded images — same budgets as the C++ reader). Nothing is ever written
//! to disk, so there is no zip-slip surface: lookups go through the virtual
//! path index only.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use image::DynamicImage;
use zip::ZipArchive;

use crate::paths::clean_rel_path;

pub const ENTRY_CACHE_BUDGET: usize = 64 * 1024 * 1024;
pub const IMAGE_CACHE_BUDGET: usize = 64 * 1024 * 1024;

/// Where the book bytes come from. `Path` reopens the zip per read (desktop /
/// Android, cheap and thread-safe); `Bytes` serves WebAssembly blobs and
/// `content://` streams that cannot be reopened by path.
#[derive(Clone)]
pub enum BookSource {
    Path(PathBuf),
    Bytes(Arc<Vec<u8>>),
}

/// In-memory reader over the shared book bytes (Read+Seek for ZipArchive).
struct MemReader {
    data: Arc<Vec<u8>>,
    pos: u64,
}

impl Read for MemReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let start = self.pos as usize;
        if start >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - start);
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for MemReader {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let next = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
            SeekFrom::End(n) => self.data.len() as i128 + n as i128,
        };
        if next < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

enum ZipKind {
    File(ZipArchive<File>),
    Mem(ZipArchive<MemReader>),
}

impl ZipKind {
    fn len(&self) -> usize {
        match self {
            ZipKind::File(z) => z.len(),
            ZipKind::Mem(z) => z.len(),
        }
    }
    fn read_indexed(&mut self, idx: usize) -> Option<Vec<u8>> {
        fn read_one<R: Read + std::io::Seek>(z: &mut ZipArchive<R>, idx: usize) -> Option<Vec<u8>> {
            let mut f = z.by_index(idx).ok()?;
            let mut buf = Vec::with_capacity(f.size() as usize);
            f.read_to_end(&mut buf).ok()?;
            Some(buf)
        }
        match self {
            ZipKind::File(z) => read_one(z, idx),
            ZipKind::Mem(z) => read_one(z, idx),
        }
    }
    /// (raw name, unix mode) for entry `idx`.
    fn meta(&mut self, idx: usize) -> Option<(String, Option<u32>)> {
        fn meta_one<R: Read + std::io::Seek>(
            z: &mut ZipArchive<R>,
            idx: usize,
        ) -> Option<(String, Option<u32>)> {
            let f = z.by_index(idx).ok()?;
            Some((f.name().to_string(), f.unix_mode()))
        }
        match self {
            ZipKind::File(z) => meta_one(z, idx),
            ZipKind::Mem(z) => meta_one(z, idx),
        }
    }
}

struct Lru<V> {
    map: HashMap<String, (V, usize)>,
    order: VecDeque<String>,
    bytes: usize,
    budget: usize,
}

impl<V> Lru<V> {
    fn new(budget: usize) -> Self {
        Lru {
            map: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }
    fn get(&mut self, key: &str) -> Option<&V> {
        if self.map.contains_key(key) {
            self.order.retain(|k| k != key);
            self.order.push_back(key.to_string());
            self.map.get(key).map(|(v, _)| v)
        } else {
            None
        }
    }
    #[allow(dead_code)]
    fn peek(&self, key: &str) -> Option<&V> {
        self.map.get(key).map(|(v, _)| v)
    }
    fn put(&mut self, key: String, value: V, size: usize) {
        if size > self.budget {
            return; // oversize entries are served but never cached
        }
        if let Some((_, old)) = self.map.remove(&key) {
            self.bytes -= old;
            self.order.retain(|k| k != &key);
        }
        while self.bytes + size > self.budget {
            match self.order.pop_front() {
                Some(old_key) => {
                    if let Some((_, sz)) = self.map.remove(&old_key) {
                        self.bytes -= sz;
                    }
                }
                None => break,
            }
        }
        self.bytes += size;
        self.order.push_back(key.clone());
        self.map.insert(key, (value, size));
    }
    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

/// Open book: virtual-path → zip entry index, plus the two LRU caches.
pub struct BookStore {
    source: BookSource,
    zip: Mutex<ZipKind>,
    entries: HashMap<String, usize>,
    entry_cache: Mutex<Lru<Arc<Vec<u8>>>>,
    image_cache: Mutex<Lru<Arc<DynamicImage>>>,
}

impl BookStore {
    fn build(source: BookSource, mut kind: ZipKind) -> Result<BookStore, String> {
        let n = kind.len();
        let mut entries: HashMap<String, usize> = HashMap::new();
        for idx in 0..n {
            let (raw_name, unix_mode) = match kind.meta(idx) {
                Some(m) => m,
                None => continue,
            };
            if let Some(mode) = unix_mode {
                if mode & 0o170000 == 0o120000 {
                    continue; // symlink: never follow
                }
            }
            let vpath = clean_rel_path(&raw_name);
            if vpath.is_empty() {
                continue;
            }
            // Duplicate clean keys: last wins (matches the QHash insert).
            // Directory placeholder entries are indexed too, like the
            // original; reading one yields empty bytes.
            entries.insert(vpath, idx);
        }
        Ok(BookStore {
            source,
            zip: Mutex::new(kind),
            entries,
            entry_cache: Mutex::new(Lru::new(ENTRY_CACHE_BUDGET)),
            image_cache: Mutex::new(Lru::new(IMAGE_CACHE_BUDGET)),
        })
    }

    pub fn source(&self) -> &BookSource {
        &self.source
    }

    pub fn has_entry(&self, rel: &str) -> bool {
        self.entries.contains_key(rel)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// All virtual paths (for index lookups in the HTTP preview).
    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }

    pub fn read_entry(&self, rel: &str) -> Option<Arc<Vec<u8>>> {
        {
            let mut cache = self.entry_cache.lock().unwrap();
            if let Some(v) = cache.get(rel) {
                return Some(v.clone());
            }
        }
        let idx = *self.entries.get(rel)?;
        let data = {
            let mut zip = self.zip.lock().unwrap();
            zip.read_indexed(idx)?
        };
        let arc = Arc::new(data);
        {
            let mut cache = self.entry_cache.lock().unwrap();
            cache.put(rel.to_string(), arc.clone(), arc.len());
        }
        Some(arc)
    }

    /// Decoded image for an entry, via the decoded-image LRU. This cache is
    /// what makes pagination measurement fast on image-heavy chapters.
    pub fn image_entry(&self, rel: &str) -> Option<Arc<DynamicImage>> {
        {
            let mut cache = self.image_cache.lock().unwrap();
            if let Some(v) = cache.get(rel) {
                return Some(v.clone());
            }
        }
        let bytes = self.read_entry(rel)?;
        let img = image::load_from_memory(&bytes).ok()?;
        let size = img.width() as usize * img.height() as usize * 4;
        let arc = Arc::new(img);
        {
            let mut cache = self.image_cache.lock().unwrap();
            cache.put(rel.to_string(), arc.clone(), size);
        }
        Some(arc)
    }

    pub fn clear_caches(&self) {
        self.entry_cache.lock().unwrap().clear();
        self.image_cache.lock().unwrap().clear();
    }
}

impl BookStore {
    pub fn open_path(path: impl Into<PathBuf>) -> Result<BookStore, String> {
        let p = path.into();
        let file =
            File::open(&p).map_err(|e| format!("cannot open {}: {e}", p.display()))?;
        let z = ZipArchive::new(file).map_err(|e| format!("not a readable zip: {e}"))?;
        Self::build(BookSource::Path(p), ZipKind::File(z))
    }

    pub fn open_bytes(data: Arc<Vec<u8>>) -> Result<BookStore, String> {
        let z = ZipArchive::new(MemReader { data: data.clone(), pos: 0 })
            .map_err(|e| format!("not a readable zip: {e}"))?;
        Self::build(BookSource::Bytes(data), ZipKind::Mem(z))
    }
}
