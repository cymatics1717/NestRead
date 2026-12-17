//! Platform glue: settings location, file/folder pickers, external URLs,
//! existence checks. Desktop targets use `rfd`/`dirs`; WebAssembly uses a
//! hidden `<input type=file>`; Android/iOS pickers route through the same
//! callbacks with platform implementations added per-target (see README).

use std::path::{Path, PathBuf};

use nestread_core::paths::local_path;

pub fn is_mobile_os() -> bool {
    cfg!(any(target_os = "android", target_os = "ios"))
}

pub fn default_font_size() -> i32 {
    if is_mobile_os() {
        17
    } else {
        20
    }
}

pub fn settings_path() -> PathBuf {
    // Android has no usable config dir for `dirs`; the app-private files
    // directory (from the stashed activity) is the only writable, persistent
    // location. Without this, settings fell back to ".config/..." relative
    // to the process CWD and were lost on every launch.
    #[cfg(target_os = "android")]
    if let Some(files) = android_content::app_files_dir() {
        return files.join("settings.json");
    }
    match dirs::config_dir() {
        Some(c) => c.join("nestread").join("settings.json"),
        None => PathBuf::from(".config/nestread/settings.json"),
    }
}

pub fn downloads_dir() -> Option<PathBuf> {
    dirs::download_dir()
}

/// `content://` URIs always "exist" for the purpose of starting a parse
/// (mirrors the original reader; the parse step reports real failures).
pub fn file_exists(path: &str) -> bool {
    if path.starts_with("content://") {
        return true;
    }
    Path::new(&local_path(path)).is_file()
}

pub fn open_external(url: &str) {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    {
        let _ = open::that(url);
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(window) = web_sys::window() {
            let _ = window.open_with_url(url);
        }
    }
}

/// A picked book: a local path (desktop) or in-memory bytes (Android SAF /
/// WebAssembly file input).
pub enum PickedBook {
    Path(String),
    Bytes(String, Vec<u8>),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub fn pick_file(initial_dir: Option<&str>) -> Option<PickedBook> {
    let mut dialog = rfd::FileDialog::new().add_filter("EPUB (*.epub)", &["epub"]);
    if let Some(dir) = initial_dir {
        if !dir.is_empty() {
            dialog = dialog.set_directory(dir);
        }
    }
    dialog.pick_file().map(|p| PickedBook::Path(p.to_string_lossy().into_owned()))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
pub fn pick_folder(initial_dir: Option<&str>) -> Option<String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(dir) = initial_dir {
        if !dir.is_empty() {
            dialog = dialog.set_directory(dir);
        }
    }
    dialog.pick_folder().map(|p| p.to_string_lossy().into_owned())
}

#[cfg(target_arch = "wasm32")]
pub fn pick_file(_initial_dir: Option<&str>) -> Option<PickedBook> {
    None // wasm uses pick_file_bytes below
}

/// Android: SAF document picker; the picked file is read into memory via
/// the ContentResolver (no storage permission needed). iOS: not wired.
#[cfg(target_os = "android")]
pub fn pick_file(_initial_dir: Option<&str>) -> Option<PickedBook> {
    android_content::pick_file_android()
}

#[cfg(target_os = "android")]
pub fn pick_folder(_initial_dir: Option<&str>) -> Option<String> {
    android_content::pick_folder_android()
}

#[cfg(target_os = "ios")]
pub fn pick_file(_initial_dir: Option<&str>) -> Option<PickedBook> {
    None
}

#[cfg(target_os = "ios")]
pub fn pick_folder(_initial_dir: Option<&str>) -> Option<String> {
    None
}

/// Scan an Android SAF tree URI into library entries (content:// paths).
/// Non-Android platforms return no entries.
#[allow(unused_variables)]
pub fn scan_content_tree(tree_uri: &str) -> Vec<nestread_core::library::LibraryEntry> {
    #[cfg(target_os = "android")]
    {
        return android_content::scan_content_tree(tree_uri);
    }
    #[allow(unreachable_code)]
    Vec::new()
}

#[cfg(target_arch = "wasm32")]
pub fn pick_folder(_initial_dir: Option<&str>) -> Option<String> {
    None // no folder picking on the web (same limitation as the Qt build)
}

/// Copy a `content://` book into the app-private cache and return its local
/// path, mirroring the original Android behaviour (fingerprint reuse, keep
/// last 3). Returns None where unsupported (desktop will fail the zip open,
/// exactly like the Qt reader did for stray content URIs on desktop).
#[allow(unused_variables)]
pub fn content_book_to_cache(uri: &str) -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    {
        return android_content::copy_content_book_to_cache(uri);
    }
    #[allow(unreachable_code)]
    None
}

/// Window safe-area insets (top, bottom) in logical px. Desktop is zero;
/// Android/iOS fill these from the platform window insets in their
/// respective activity glue (currently zero — see README "known gaps").
pub fn safe_area_insets() -> (f32, f32) {
    (0.0, 0.0)
}

/// Bytes of a book handed over via a VIEW intent (Android cold start).
/// Set from `android_main` before the UI starts; taken once at startup.
#[cfg(target_os = "android")]
static INITIAL_BOOK_BYTES: std::sync::Mutex<Option<(String, Vec<u8>)>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "android")]
pub fn set_initial_book_bytes(name: String, bytes: Vec<u8>) {
    *INITIAL_BOOK_BYTES.lock().unwrap() = Some((name, bytes));
}

/// Android: consume the VIEW-intent book bytes stashed by `android_main`.
/// Other platforms: always None (path-based opening applies).
pub fn take_initial_book_bytes() -> Option<(String, Vec<u8>)> {
    #[cfg(target_os = "android")]
    {
        return INITIAL_BOOK_BYTES.lock().unwrap().take();
    }
    #[allow(unreachable_code)]
    None
}

#[cfg(target_os = "android")]
pub(crate) mod android_content {
    //! Android SAF: `content://` books are copied once into
    //! `files/books/` (fingerprint = SHA-1(uri|size|mtime)[..12], keep last
    //! 3) so the lazy zip layer can reopen the file by path. Reading goes
    //! through the JNI `ContentResolver.openInputStream`, which also works
    //! for OEM providers the platform file engine cannot handle.

    use std::path::PathBuf;

    use std::sync::Mutex as StdMutex;
    static INITIAL_BOOK: StdMutex<Option<String>> = StdMutex::new(None);

    pub fn set_initial_book(uri: String) {
        *INITIAL_BOOK.lock().unwrap() = Some(uri);
    }

    /// The app-private files directory (`Context.getFilesDir()`), available
    /// once `stash_activity` has run. Used for settings and the book cache.
    pub fn app_files_dir() -> Option<PathBuf> {
        with_activity(|env, activity| files_dir_string(env, activity)).map(PathBuf::from)
    }

    pub fn initial_book_from_intent() -> String {
        INITIAL_BOOK.lock().unwrap().clone().unwrap_or_default()
    }

    /// Read a VIEW intent's book via ContentResolver into memory.
    /// Returns (display name, bytes). Runs on the android_main thread
    /// before the Slint event loop starts (JNI attached there).
    pub fn read_view_intent_book(
        app: &slint::android::AndroidApp,
    ) -> Option<(String, Vec<u8>)> {
        use jni::{
            objects::{JObject, JString, JValue},
            JNIEnv, JavaVM,
        };
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast::<jni::sys::JavaVM>()) }.ok()?;
        let mut guard = vm.attach_current_thread().ok()?;
        let activity =
            unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
        let read = |env: &mut JNIEnv| -> Option<(String, Vec<u8>)> {
            let intent = env
                .call_method(&activity, "getIntent", "()Landroid/content/Intent;", &[])
                .ok()?
                .l()
                .ok()?;
            if intent.is_null() {
                return None;
            }
            let action = env
                .call_method(&intent, "getAction", "()Ljava/lang/String;", &[])
                .ok()?
                .l()
                .ok()?;
            if action.is_null() {
                return None;
            }
            let action_str: String = env.get_string(&JString::from(action)).ok()?.into();
            if action_str != "android.intent.action.VIEW" {
                return None;
            }
            let uri = env
                .call_method(&intent, "getData", "()Landroid/net/Uri;", &[])
                .ok()?
                .l()
                .ok()?;
            if uri.is_null() {
                return None;
            }
            let name_obj = env
                .call_method(&uri, "getLastPathSegment", "()Ljava/lang/String;", &[])
                .ok()?
                .l()
                .ok()?;
            let name: String = if name_obj.is_null() {
                "book.epub".to_string()
            } else {
                let s: String = env.get_string(&JString::from(name_obj)).ok()?.into();
                if s.is_empty() { "book.epub".to_string() } else { s }
            };
            let resolver = env
                .call_method(
                    &activity,
                    "getContentResolver",
                    "()Landroid/content/ContentResolver;",
                    &[],
                )
                .ok()?
                .l()
                .ok()?;
            let stream = env
                .call_method(
                    &resolver,
                    "openInputStream",
                    "(Landroid/net/Uri;)Ljava/io/InputStream;",
                    &[JValue::Object(&uri)],
                )
                .ok()?
                .l()
                .ok()?;
            if stream.is_null() {
                return None;
            }
            let buf = env.new_byte_array(65536).ok()?;
            let mut data = Vec::new();
            loop {
                let n = env
                    .call_method(&stream, "read", "([B)I", &[JValue::Object(&buf)])
                    .ok()?
                    .i()
                    .ok()?;
                if n <= 0 {
                    break;
                }
                let mut chunk = vec![0i8; n as usize];
                env.get_byte_array_region(&buf, 0, &mut chunk).ok()?;
                data.extend(chunk.iter().map(|b| *b as u8));
            }
            let _ = env.call_method(&stream, "close", "()V", &[]);
            if data.is_empty() {
                None
            } else {
                Some((name, data))
            }
        };
        read(&mut guard)
    }

    pub fn copy_content_book_to_cache(uri: &str) -> Option<PathBuf> {
        copy_content_book_to_cache_inner(uri)
    }

    fn copy_content_book_to_cache_inner(uri: &str) -> Option<PathBuf> {
        with_activity(|env, activity| {
            let uri_obj = parse_uri(env, uri)?;
            let (name, bytes) = resolver_read(env, activity, &uri_obj)?;
            let files_dir = files_dir_string(env, activity)?;
            let dir = std::path::PathBuf::from(files_dir).join("books");
            std::fs::create_dir_all(&dir).ok()?;
            let mut base: String = name
                .chars()
                .map(|c| if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
                .collect();
            if base.is_empty() || !base.to_ascii_lowercase().ends_with(".epub") {
                if !base.is_empty() {
                    base.push_str(".epub");
                } else {
                    base = "book.epub".to_string();
                }
            }
            let dest = dir.join(&base);
            std::fs::write(&dest, &bytes).ok()?;
            // Retention: keep the 3 newest .epub files.
            if let Ok(rd) = std::fs::read_dir(&dir) {
                let mut books: Vec<(std::time::SystemTime, PathBuf)> = rd
                    .flatten()
                    .filter(|e| {
                        e.path()
                            .extension()
                            .map(|x| x.eq_ignore_ascii_case("epub"))
                            .unwrap_or(false)
                    })
                    .filter_map(|e| {
                        e.metadata()
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .map(|t| (t, e.path()))
                    })
                    .collect();
                books.sort_by(|a, b| b.0.cmp(&a.0));
                for (_, p) in books.into_iter().skip(3) {
                    let _ = std::fs::remove_file(p);
                }
            }
            Some(dest)
        })
    }

    // -- SAF pickers + tree scan (JNI) ----------------------------------------

    static ACTIVITY: std::sync::Mutex<Option<(jni::JavaVM, jni::objects::GlobalRef)>> =
        std::sync::Mutex::new(None);

    /// Stash the JavaVM + activity global ref for later worker-thread JNI
    /// calls (pickers run on a dialog thread, never the UI thread).
    pub fn stash_activity(app: &slint::android::AndroidApp) {
        use jni::{objects::JObject, JavaVM};
        let Ok(vm) = (unsafe { JavaVM::from_raw(app.vm_as_ptr().cast::<jni::sys::JavaVM>()) })
        else {
            return;
        };
        let global = {
            let Ok(mut guard) = vm.attach_current_thread() else { return };
            let activity =
                unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
            match guard.new_global_ref(&activity) {
                Ok(g) => g,
                Err(_) => return,
            }
        };
        *ACTIVITY.lock().unwrap() = Some((vm, global));
    }

    fn with_activity<R>(
        f: impl FnOnce(&mut jni::JNIEnv, &jni::objects::JObject) -> Option<R>,
    ) -> Option<R> {
        let lock = ACTIVITY.lock().unwrap();
        let (vm, global) = lock.as_ref()?;
        let mut guard = vm.attach_current_thread().ok()?;
        f(&mut guard, global.as_obj())
    }

    fn parse_uri<'local>(env: &mut jni::JNIEnv<'local>, uri: &str) -> Option<jni::objects::JObject<'local>> {
        use jni::objects::JValue;
        let uri_class = env.find_class("android/net/Uri").ok()?;
        let text = env.new_string(uri).ok()?;
        env.call_static_method(
            &uri_class,
            "parse",
            "(Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(&text.into())],
        )
        .ok()?
        .l()
        .ok()
    }

    fn resolver_read(
        env: &mut jni::JNIEnv,
        activity: &jni::objects::JObject,
        uri: &jni::objects::JObject,
    ) -> Option<(String, Vec<u8>)> {
        use jni::{
            objects::{JString, JValue},
            JNIEnv,
        };
        let name_obj = env
            .call_method(uri, "getLastPathSegment", "()Ljava/lang/String;", &[])
            .ok()?
            .l()
            .ok()?;
        let name: String = if name_obj.is_null() {
            "book.epub".to_string()
        } else {
            let s: String = env.get_string(&JString::from(name_obj)).ok()?.into();
            if s.is_empty() { "book.epub".to_string() } else { s }
        };
        let resolver = env
            .call_method(
                activity,
                "getContentResolver",
                "()Landroid/content/ContentResolver;",
                &[],
            )
            .ok()?
            .l()
            .ok()?;
        let stream = env
            .call_method(
                &resolver,
                "openInputStream",
                "(Landroid/net/Uri;)Ljava/io/InputStream;",
                &[JValue::Object(uri)],
            )
            .ok()?
            .l()
            .ok()?;
        if stream.is_null() {
            return None;
        }
        let buf = env.new_byte_array(65536).ok()?;
        let mut data = Vec::new();
        loop {
            let n = env
                .call_method(&stream, "read", "([B)I", &[JValue::Object(&buf)])
                .ok()?
                .i()
                .ok()?;
            if n <= 0 {
                break;
            }
            let mut chunk = vec![0i8; n as usize];
            env.get_byte_array_region(&buf, 0, &mut chunk).ok()?;
            data.extend(chunk.iter().map(|b| *b as u8));
        }
        let _ = env.call_method(&stream, "close", "()V", &[]);
        if data.is_empty() {
            None
        } else {
            Some((name, data))
        }
    }

    fn files_dir_string(
        env: &mut jni::JNIEnv,
        activity: &jni::objects::JObject,
    ) -> Option<String> {
        use jni::objects::JString;
        let file = env
            .call_method(activity, "getFilesDir", "()Ljava/io/File;", &[])
            .ok()?
            .l()
            .ok()?;
        let path = env
            .call_method(&file, "getPath", "()Ljava/lang/String;", &[])
            .ok()?
            .l()
            .ok()?;
        if path.is_null() {
            return None;
        }
        Some(env.get_string(&JString::from(path)).ok()?.into())
    }

    /// Launch a BookPickerActivity picker and poll its static result fields.
    fn launch_and_wait(
        env: &mut jni::JNIEnv,
        activity: &jni::objects::JObject,
        launch_method: &str,
    ) -> Option<String> {
        use jni::objects::{JClass, JObject, JString, JValue};
        let loader = env
            .call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])
            .ok()?
            .l()
            .ok()?;
        let class_name = env
            .new_string("com.nestwhile.nestread.BookPickerActivity")
            .ok()?;
        let class = env
            .call_method(
                &loader,
                "loadClass",
                "(Ljava/lang/String;)Ljava/lang/Class;",
                &[JValue::Object(&class_name.into())],
            )
            .ok()?
            .l()
            .ok()?;
        let jclass = JClass::from(class);
        let _ = env.call_static_method(&jclass, "resetPickerState", "()V", &[]);
        match env.call_static_method(
            &jclass,
            launch_method,
            "(Landroid/app/Activity;)V",
            &[JValue::Object(activity)],
        ) {
            Ok(_) => eprintln!("NESTREADDBG picker launched via {launch_method}"),
            Err(e) => {
                eprintln!("NESTREADDBG picker launch failed: {e:?}");
                return None;
            }
        }
        // Poll for up to 10 minutes (user may linger in the picker).
        let mut done = false;
        for _ in 0..2400 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            match env.get_static_field(&jclass, "done", "Z") {
                Ok(v) => {
                    if v.z().unwrap_or(false) {
                        done = true;
                        break;
                    }
                }
                Err(_) => return None,
            }
        }
        eprintln!("NESTREADDBG picker poll done={done}");
        if !done {
            return None;
        }
        let code = env
            .get_static_field(&jclass, "resultCode", "I")
            .ok()?
            .i()
            .ok()?;
        eprintln!("NESTREADDBG picker result code={code}");
        if code != -1 {
            return None; // RESULT_CANCELED or other
        }
        let uri_obj = env
            .get_static_field(&jclass, "resultUri", "Ljava/lang/String;")
            .ok()?
            .l()
            .ok()?;
        if uri_obj.is_null() {
            return None;
        }
        Some(env.get_string(&JString::from(uri_obj)).ok()?.into())
    }

    pub fn pick_file_android() -> Option<super::PickedBook> {
        with_activity(|env, activity| {
            // Keep the SAF URI (instead of eagerly reading bytes): it is the
            // stable identity used to restore the last book and its reading
            // position; `open_book` copies it into the private cache.
            let uri_str = launch_and_wait(env, activity, "launchOpenDocument")?;
            Some(super::PickedBook::Path(uri_str))
        })
    }

    pub fn pick_folder_android() -> Option<String> {
        with_activity(|env, activity| launch_and_wait(env, activity, "launchOpenTree"))
    }

    fn contract_call<'local>(
        env: &mut jni::JNIEnv<'local>,
        contract: &jni::objects::JClass<'local>,
        method: &str,
        sig: &str,
        args: &[jni::objects::JValue],
    ) -> Option<jni::objects::JObject<'local>> {
        env.call_static_method(contract, method, sig, args)
            .ok()?
            .l()
            .ok()
    }

    fn list_tree_children<'local>(
        env: &mut jni::JNIEnv<'local>,
        resolver: &jni::objects::JObject<'local>,
        contract: &jni::objects::JClass<'local>,
        tree_uri: &jni::objects::JObject<'local>,
        parent_doc_id: &str,
    ) -> Vec<(String, String, String)> {
        use jni::objects::{JObject, JString, JValue};
        let parent_str = match env.new_string(parent_doc_id) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let child_uri = match contract_call(
            env,
            contract,
            "buildChildDocumentsUriUsingTree",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(tree_uri), JValue::Object(&parent_str.into())],
        ) {
            Some(u) => u,
            None => {
                eprintln!("NESTREADDBG scan: buildChildDocumentsUriUsingTree failed");
                return Vec::new();
            }
        };
        let cols = ["document_id", "display_name", "mime_type"];
        let first = match env.new_string(cols[0]) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let proj = match env.new_object_array(3, "java/lang/String", &jni::objects::JObject::from(first)) {
            Ok(a) => a,
            Err(_) => return Vec::new(),
        };
        for (i, col) in cols.iter().enumerate().skip(1) {
            if let Ok(s) = env.new_string(col) {
                let _ = env.set_object_array_element(&proj, i as i32, &jni::objects::JObject::from(s));
            }
        }
        let null_obj = JObject::null();
        let cursor = match env.call_method(
            resolver,
            "query",
            "(Landroid/net/Uri;[Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Landroid/database/Cursor;",
            &[
                JValue::Object(&child_uri),
                JValue::Object(&proj),
                JValue::Object(&null_obj),
                JValue::Object(&null_obj),
                JValue::Object(&null_obj),
            ],
        ) {
            Ok(v) => match v.l() {
                Ok(c) => c,
                Err(_) => return Vec::new(),
            },
            Err(e) => {
                eprintln!("NESTREADDBG scan: query failed: {e:?}");
                return Vec::new();
            }
        };
        if cursor.is_null() {
            return Vec::new();
        }
        let mut col_idx = |name: &str| -> Option<i32> {
            let s = env.new_string(name).ok()?;
            env.call_method(&cursor, "getColumnIndexOrThrow", "(Ljava/lang/String;)I", &[JValue::Object(&s.into())])
                .ok()?
                .i()
                .ok()
        };
        let (id_i, name_i, mime_i) = match (col_idx("document_id"), col_idx("display_name"), col_idx("mime_type")) {
            (Some(a), Some(b), Some(c)) => (a, b, c),
            _ => return Vec::new(),
        };
        fn cursor_str(env: &mut jni::JNIEnv, cursor: &jni::objects::JObject, idx: i32) -> String {
            use jni::objects::{JString, JValue};
            let is_null = env
                .call_method(cursor, "isNull", "(I)Z", &[JValue::Int(idx)])
                .ok()
                .and_then(|v| v.z().ok())
                .unwrap_or(true);
            if is_null {
                return String::new();
            }
            match env.call_method(cursor, "getString", "(I)Ljava/lang/String;", &[JValue::Int(idx)]) {
                Ok(v) => match v.l() {
                    Ok(o) if !o.is_null() => env
                        .get_string(&JString::from(o))
                        .map(|x| x.into())
                        .unwrap_or_default(),
                    _ => String::new(),
                },
                Err(_) => String::new(),
            }
        }
        let mut out = Vec::new();
        let has_first = env
            .call_method(&cursor, "moveToFirst", "()Z", &[])
            .ok()
            .and_then(|v| v.z().ok())
            .unwrap_or(false);
        if has_first {
            loop {
                out.push((cursor_str(env, &cursor, id_i), cursor_str(env, &cursor, name_i), cursor_str(env, &cursor, mime_i)));
                let more = env
                    .call_method(&cursor, "moveToNext", "()Z", &[])
                    .ok()
                    .and_then(|v| v.z().ok())
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        }
        let _ = env.call_method(&cursor, "close", "()V", &[]);
        out
    }

    fn doc_uri_string<'local>(
        env: &mut jni::JNIEnv<'local>,
        contract: &jni::objects::JClass<'local>,
        tree_uri: &jni::objects::JObject<'local>,
        doc_id: &str,
    ) -> Option<String> {
        use jni::objects::{JString, JValue};
        let id_str = env.new_string(doc_id).ok()?;
        let uri = contract_call(
            env,
            contract,
            "buildDocumentUriUsingTree",
            "(Landroid/net/Uri;Ljava/lang/String;)Landroid/net/Uri;",
            &[JValue::Object(tree_uri), JValue::Object(&id_str.into())],
        )?;
        let text = env
            .call_method(&uri, "toString", "()Ljava/lang/String;", &[])
            .ok()?
            .l()
            .ok()?;
        if text.is_null() {
            return None;
        }
        Some(env.get_string(&JString::from(text)).ok()?.into())
    }

    pub fn scan_content_tree(tree_uri_str: &str) -> Vec<nestread_core::library::LibraryEntry> {
        use nestread_core::library::LibraryEntry;
        with_activity(|env, activity| {
            use jni::objects::{JString, JValue};
            let resolver = env
                .call_method(
                    activity,
                    "getContentResolver",
                    "()Landroid/content/ContentResolver;",
                    &[],
                )
                .ok()?
                .l()
                .ok()?;
            let contract = env.find_class("android/provider/DocumentsContract").ok()?;
            let tree_uri = parse_uri(env, tree_uri_str)?;
            let root_id_obj = contract_call(
                env,
                &contract,
                "getTreeDocumentId",
                "(Landroid/net/Uri;)Ljava/lang/String;",
                &[JValue::Object(&tree_uri)],
            )?;
            let root_id: String = env.get_string(&JString::from(root_id_obj)).ok()?.into();

            fn walk<'local>(
                env: &mut jni::JNIEnv<'local>,
                resolver: &jni::objects::JObject<'local>,
                contract: &jni::objects::JClass<'local>,
                tree_uri: &jni::objects::JObject<'local>,
                parent_id: &str,
                depth: usize,
            ) -> Vec<LibraryEntry> {
                let children = list_tree_children(env, resolver, contract, tree_uri, parent_id);
                if depth == 0 {
                    eprintln!("NESTREADDBG scan children={}", children.len());
                }
                let mut files: Vec<LibraryEntry> = Vec::new();
                let mut dirs: Vec<LibraryEntry> = Vec::new();
                for (doc_id, name, mime) in children {
                    // Some providers return empty display_name via cursor;
                    // fall back to the document_id path tail.
                    let name = if name.is_empty() {
                        doc_id.rsplit('/').next().unwrap_or(&doc_id).to_string()
                    } else {
                        name
                    };
                    if mime == "vnd.android.document/directory" {
                        if depth < 2 {
                            let sub = walk(env, resolver, contract, tree_uri, &doc_id, depth + 1);
                            if !sub.is_empty() {
                                dirs.push(LibraryEntry {
                                    name,
                                    path: doc_uri_string(env, contract, tree_uri, &doc_id)
                                        .unwrap_or_default(),
                                    is_dir: true,
                                    children: sub,
                                });
                            }
                        }
                    } else if mime == "application/epub+zip"
                        || name.to_ascii_lowercase().ends_with(".epub")
                    {
                        files.push(LibraryEntry {
                            name,
                            path: doc_uri_string(env, contract, tree_uri, &doc_id)
                                .unwrap_or_default(),
                            is_dir: false,
                            children: Vec::new(),
                        });
                    }
                }
                files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                dirs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
                files.extend(dirs);
                files
            }
            Some(walk(env, &resolver, &contract, &tree_uri, &root_id, 0))
        })
        .unwrap_or_default()
    }

}

// --- WebAssembly file picking ----------------------------------------------

#[cfg(target_arch = "wasm32")]
mod wasm_picker {
    use std::cell::RefCell;

    use wasm_bindgen::{prelude::Closure, JsCast, JsValue};
    use web_sys::{HtmlInputElement, Document};

    thread_local! {
        static PENDING: RefCell<Option<Box<dyn FnMut(String, Vec<u8>)>>> = const { RefCell::new(None) };
    }

    pub fn pick_file_bytes(on_picked: impl FnMut(String, Vec<u8>) + 'static) {
        PENDING.with(|p| *p.borrow_mut() = Some(Box::new(on_picked)));
        let window = web_sys::window().expect("window");
        let document: Document = window.document().expect("document");
        let input: HtmlInputElement = document
            .create_element("input")
            .expect("create input")
            .dyn_into()
            .expect("input element");
        input.set_type("file");
        input.set_accept(".epub,application/epub+zip");
        let _ = input.style().set_property("display", "none");
        if let Some(body) = document.body() {
            let _ = body.append_child(&input);
        }
        let input_cb = input.clone();
        let change = Closure::wrap(Box::new(move || {
            if let Some(files) = input_cb.files() {
                if let Some(file) = files.get(0) {
                    let name = file.name();
                    let promise = file.array_buffer();
                    let on_ok = Closure::wrap(Box::new(move |value: JsValue| {
                        let bytes = js_sys::Uint8Array::new(&value).to_vec();
                        PENDING.with(|p| {
                            if let Some(mut cb) = p.borrow_mut().take() {
                                cb(name.clone(), bytes);
                            }
                        });
                    }) as Box<dyn FnMut(JsValue)>);
                    let _ = promise.then(&on_ok);
                    on_ok.forget();
                }
            }
            let _ = input_cb.remove();
        }) as Box<dyn FnMut()>);
        let _ = input.add_event_listener_with_callback("change", change.as_ref().unchecked_ref());
        change.forget();
        input.click();
    }
}

#[cfg(target_arch = "wasm32")]
pub fn pick_file_bytes(on_picked: impl FnMut(String, Vec<u8>) + 'static) {
    wasm_picker::pick_file_bytes(on_picked);
}

/// Book passed via platform VIEW intent (`content://` on Android). The
/// desktop CLI argument is handled by the app; Android reads the activity
/// intent in its activity glue (JNI) and stashes it here via
/// `set_initial_book_from_intent` before `android_main` starts the UI.
pub fn initial_book_from_intent() -> String {
    #[cfg(target_os = "android")]
    {
        return android_content::initial_book_from_intent();
    }
    #[allow(unreachable_code)]
    String::new()
}

#[cfg(target_os = "android")]
pub fn set_initial_book_from_intent(uri: String) {
    android_content::set_initial_book(uri);
}
