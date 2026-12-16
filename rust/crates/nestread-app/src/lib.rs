//! NestRead app library. The binary target is a thin wrapper; this lib also
//! provides the Android/Wasm entry points.

pub mod app;
pub mod http;
pub mod platform;

pub fn run_app() {
    app::run();
}

/// WebAssembly entry point: `#[wasm_bindgen(start)]` runs on module load.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn wasm_start() {
    run_app();
}

/// Shim for `std::__ndk1::__hash_memory(const void*, size_t)`, referenced by
/// a C++ object linked into the app but no longer exported by the NDK's
/// libc++_shared.so (checked NDK 27/29). Without it dlopen fails on device.
/// Algorithm: libc++'s legacy MurmurHash64A (seed 0); exact bit output only
/// feeds unordered-container bucket choices inside dependencies.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
#[export_name = "_ZNSt6__ndk113__hash_memoryEPKvm"]
pub extern "C" fn nestread_libcxx_hash_memory(ptr: *const u8, len: usize) -> usize {
    const M: u64 = 0xc6a4_a793_5bd1_e995;
    let mut h: u64 = (len as u64).wrapping_mul(M);
    let mut data = unsafe { std::slice::from_raw_parts(ptr, len) };
    while data.len() >= 8 {
        let mut k = u64::from_le_bytes(data[..8].try_into().unwrap());
        k = k.wrapping_mul(M);
        k ^= k >> 47;
        k = k.wrapping_mul(M);
        h ^= k;
        h = h.wrapping_mul(M);
        data = &data[8..];
    }
    if !data.is_empty() {
        let mut k: u64 = 0;
        for (i, b) in data.iter().enumerate() {
            k |= (*b as u64) << (8 * i);
        }
        h ^= k.wrapping_mul(M);
        h = h.wrapping_mul(M);
    }
    h ^= h >> 47;
    h = h.wrapping_mul(M);
    h ^= h >> 47;
    h as usize
}

/// Android entry point (android-activity backend).
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    // Cold start via "Open with" (VIEW intent): read the picked book into
    // memory now; the app startup consumes it as an in-memory source.
    // (Done before init() consumes `app`; the JavaVM already exists.)
    if let Some((name, bytes)) = platform::android_content::read_view_intent_book(&app) {
        platform::set_initial_book_bytes(name, bytes);
    }
    platform::android_content::stash_activity(&app);
    slint::android::init(app).unwrap();
    run_app();
}
