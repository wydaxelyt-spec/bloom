//! Opening, listing and extracting archives.
use crate::com::*;
use crate::ffi::*;
use crate::library::{Format, Library, Strings};
use crate::{safety, Control, Error, Result};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct Entry {
    pub index: u32,
    /// Name exactly as stored, with `/` separators.
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub packed: u64,
    pub modified: Option<std::time::SystemTime>,
    pub encrypted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overwrite {
    KeepBoth,
    Replace,
    Skip,
}

pub struct ExtractOptions {
    pub destination: PathBuf,
    /// Entry indices to extract; `None` means everything.
    pub selection: Option<Vec<u32>>,
    pub overwrite: Overwrite,
}

#[derive(Debug, Default)]
pub struct ExtractReport {
    pub files: usize,
    pub skipped: usize,
    /// Entry name and the reason it wasn't written.
    pub failed: Vec<(String, String)>,
}

/// A temporary folder that is removed when dropped.
pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    pub(crate) fn new() -> Result<TempDir> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("bloom-{}-{nanos}-{n}", std::process::id()));
            // create_dir fails on an existing folder, so nobody can pre-plant it.
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(TempDir(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Archive {
    lib: Arc<Library>,
    handle: *mut c_void,
    pub format: String,
    pub path: PathBuf,
    entries: Vec<Entry>,
    password: Option<String>,
    /// Windows "downloaded from the internet" marker of the original file.
    zone: Option<Vec<u8>>,
    _temp: Option<TempDir>,
}

// SAFETY: 7-Zip handlers are not tied to a thread. Methods that call into one
// take `&mut self`, so calls never overlap.
unsafe impl Send for Archive {}

impl Drop for Archive {
    fn drop(&mut self) {
        // SAFETY: we own one reference to an open handler.
        unsafe {
            let vtbl = *self.handle.cast::<*const InArchiveVtbl>();
            ((*vtbl).close)(self.handle);
            release_foreign(self.handle);
        }
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Formats worth trying for a file, best guess first.
fn candidates<'a>(lib: &'a Library, path: &Path) -> Result<Vec<&'a Format>> {
    let mut head = Vec::new();
    File::open(path)?.take(1 << 16).read_to_end(&mut head)?;
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut scored: Vec<(u8, &Format)> = lib
        .formats
        .iter()
        .filter_map(|f| {
            let by_ext = f.extensions.iter().any(|e| *e == ext);
            let by_sig = f.signatures.iter().any(|s| head.get(f.signature_offset..).is_some_and(|h| h.starts_with(s)));
            let mut score = match (by_ext, by_sig) {
                (true, true) => 3,
                (false, true) => 2,
                (true, false) => 1,
                _ => return None,
            };
            // Disc images often carry both; UDF holds the complete tree.
            if by_ext && f.name.eq_ignore_ascii_case("udf") {
                score = 4;
            }
            Some((score, f))
        })
        .collect();
    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Ok(scored.into_iter().map(|(_, f)| f).collect())
}

impl Archive {
    pub fn open(lib: Arc<Library>, path: &Path, password: Option<&str>, control: &Arc<Control>) -> Result<Archive> {
        let zone = read_zone(path);
        let mut archive = Self::open_one(lib.clone(), path, password)?;
        archive.zone = zone;
        // "x.tar.gz" and "x.7z.001" wrap another archive; show its contents.
        for _ in 0..2 {
            let wrapper = ["gzip", "bzip2", "xz", "zstd", "lzma", "lzma86", "z", "split"]
                .iter()
                .any(|w| archive.format.eq_ignore_ascii_case(w));
            if !wrapper || archive.entries.len() != 1 {
                break;
            }
            let inner = archive.entries[0].path.to_lowercase();
            let is_archive = inner.ends_with(".tar") || inner.ends_with(".cpio");
            if !is_archive && !archive.format.eq_ignore_ascii_case("split") {
                break;
            }
            let temp = TempDir::new()?;
            let options = ExtractOptions { destination: temp.0.clone(), selection: None, overwrite: Overwrite::KeepBoth };
            let report = archive.extract(&options, control)?;
            if let Some((_, why)) = report.failed.first() {
                return Err(Error::Engine(why.clone()));
            }
            let Some(unpacked) = safety::sanitize(&archive.entries[0].path).map(|p| temp.0.join(p)) else { break };
            match Self::open_one(lib.clone(), &unpacked, password) {
                Ok(mut next) => {
                    next.path = archive.path.clone();
                    next.zone = archive.zone.take();
                    next._temp = Some(temp);
                    archive = next;
                }
                Err(Error::Unsupported) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(archive)
    }

    fn open_one(lib: Arc<Library>, path: &Path, password: Option<&str>) -> Result<Archive> {
        let path = path.canonicalize()?;
        let asked = Arc::new(AtomicBool::new(false));
        for format in candidates(&lib, &path)? {
            let Some(handle) = lib.create_object(&format.class_id, &IID_IN_ARCHIVE) else { continue };
            let stream = ComRef::new(Input(FileStream(Mutex::new(File::open(&path)?))));
            let callback = ComRef::new(OpenCallback {
                strings: lib.strings,
                password: password.map(str::to_owned),
                asked: asked.clone(),
                first: path.clone(),
            });
            let limit: u64 = 1 << 23;
            // SAFETY: handle is an IInArchive; stream and callback are live.
            let hr = unsafe {
                let vtbl = *handle.cast::<*const InArchiveVtbl>();
                ((*vtbl).open)(handle, stream.ptr(0), &limit, callback.ptr(0))
            };
            if hr != S_OK {
                // SAFETY: we own the only reference.
                unsafe { release_foreign(handle) };
                continue;
            }
            let mut archive = Archive {
                lib: lib.clone(),
                handle,
                format: format.name.clone(),
                path: path.clone(),
                entries: Vec::new(),
                password: password.map(str::to_owned),
                zone: None,
                _temp: None,
            };
            archive.entries = archive.read_entries()?;
            return Ok(archive);
        }
        Err(match (asked.load(Ordering::Relaxed), password) {
            (true, None) => Error::PasswordRequired,
            (true, Some(_)) => Error::WrongPassword,
            _ => Error::Unsupported,
        })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn has_encrypted_entries(&self) -> bool {
        self.entries.iter().any(|e| e.encrypted)
    }

    pub fn set_password(&mut self, password: &str) {
        self.password = Some(password.to_owned());
    }

    fn read_entries(&self) -> Result<Vec<Entry>> {
        let strings = self.lib.strings;
        // SAFETY: handle is an open IInArchive.
        unsafe {
            let vtbl = *self.handle.cast::<*const InArchiveVtbl>();
            let mut count = 0;
            if ((*vtbl).count)(self.handle, &mut count) != S_OK {
                return Err(Error::Unsupported);
            }
            let mut entries = Vec::with_capacity(count.min(1 << 16) as usize);
            for index in 0..count {
                let get = |prop| {
                    let mut v = PropVariant::empty();
                    ((*vtbl).property)(self.handle, index, prop, &mut v);
                    v
                };
                let number = |prop| {
                    let v = get(prop);
                    match v.vt {
                        VT_UI8 | VT_FILETIME => Some(v.data[0]),
                        VT_UI4 => Some(u64::from(v.data[0] as u32)),
                        _ => None,
                    }
                };
                let flag = |prop| {
                    let v = get(prop);
                    v.vt == VT_BOOL && v.data[0] as u16 != 0
                };
                let mut name = get(KPID_PATH);
                let mut path = strings.read_text(&name).unwrap_or_default().replace('\\', "/");
                strings.clear(&mut name);
                if path.is_empty() {
                    // Single-file formats may not store a name.
                    let stem = self.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let tar = self.path.extension().is_some_and(|e| {
                        ["tgz", "tbz", "tbz2", "txz", "tzst"].iter().any(|t| e.eq_ignore_ascii_case(t))
                    });
                    path = if tar { format!("{stem}.tar") } else { stem };
                }
                entries.push(Entry {
                    index,
                    path,
                    is_dir: flag(KPID_IS_DIR),
                    size: number(KPID_SIZE),
                    packed: number(KPID_PACK_SIZE).unwrap_or(0),
                    modified: number(KPID_MTIME).and_then(filetime_to_system),
                    encrypted: flag(KPID_ENCRYPTED),
                });
            }
            Ok(entries)
        }
    }

    /// How many selected files already exist at the destination.
    pub fn conflicts(&self, options: &ExtractOptions) -> usize {
        self.selected(&options.selection)
            .filter(|e| !e.is_dir)
            .filter_map(|e| safety::sanitize(&e.path))
            .filter(|p| options.destination.join(p).exists())
            .count()
    }

    pub fn warnings(&self, options: &ExtractOptions) -> Vec<safety::Warning> {
        let unpacked = self.selected(&options.selection).filter_map(|e| e.size).fold(0u64, u64::saturating_add);
        let packed = fs::metadata(&self.path).map_or(0, |m| m.len());
        safety::assess(unpacked, packed, crate::platform::free_space(&options.destination))
    }

    fn selected<'a>(&'a self, selection: &'a Option<Vec<u32>>) -> impl Iterator<Item = &'a Entry> {
        self.entries
            .iter()
            .filter(move |e| selection.as_ref().map_or(true, |s| s.contains(&e.index)))
    }

    pub fn extract(&mut self, options: &ExtractOptions, control: &Arc<Control>) -> Result<ExtractReport> {
        fs::create_dir_all(&options.destination)?;
        self.run(Some(options), options.selection.clone(), control)
    }

    /// Decompresses everything without writing, to check integrity.
    pub fn test(&mut self, control: &Arc<Control>) -> Result<ExtractReport> {
        self.run(None, None, control)
    }

    fn run(&mut self, options: Option<&ExtractOptions>, selection: Option<Vec<u32>>, control: &Arc<Control>) -> Result<ExtractReport> {
        let selection = selection.map(|mut s| {
            s.sort_unstable();
            s.dedup();
            s.retain(|&i| (i as usize) < self.entries.len());
            s
        });
        control.total.store(0, Ordering::Relaxed);
        control.done.store(0, Ordering::Relaxed);
        let state = Arc::new(Mutex::new(ExtractState::default()));
        let callback = ComRef::new(ExtractCallback {
            strings: self.lib.strings,
            control: control.clone(),
            state: state.clone(),
            entries: self.entries.clone(),
            destination: options.map(|o| o.destination.clone()),
            overwrite: options.map_or(Overwrite::Skip, |o| o.overwrite),
            password: self.password.clone(),
            zone: self.zone.clone(),
        });
        let (list, count) = match &selection {
            Some(s) => (s.as_ptr(), s.len() as u32),
            None => (std::ptr::null(), u32::MAX),
        };
        if count == 0 {
            return Ok(ExtractReport::default());
        }
        // SAFETY: handle is an open IInArchive; `list` outlives the call.
        let hr = unsafe {
            let vtbl = *self.handle.cast::<*const InArchiveVtbl>();
            ((*vtbl).extract)(self.handle, list, count, i32::from(options.is_none()), callback.ptr(0))
        };
        let mut state = state.lock().map_err(|_| Error::Engine("internal lock failed".into()))?;
        state.discard();
        if control.cancelled() {
            return Err(Error::Cancelled);
        }
        if state.password_missing {
            return Err(Error::PasswordRequired);
        }
        if state.wrong_password {
            return Err(Error::WrongPassword);
        }
        if hr != S_OK && state.report.failed.is_empty() {
            return Err(Error::Engine(format!("Extraction stopped (code {:#010x}).", hr as u32)));
        }
        Ok(std::mem::take(&mut state.report))
    }
}

fn read_zone(path: &Path) -> Option<Vec<u8>> {
    if !cfg!(windows) {
        return None;
    }
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let mut data = Vec::new();
    File::open(stream).ok()?.take(4096).read_to_end(&mut data).ok()?;
    Some(data)
}

// ---- Open callback ----

struct OpenCallback {
    strings: Strings,
    password: Option<String>,
    asked: Arc<AtomicBool>,
    first: PathBuf,
}

#[repr(C)]
struct OpenVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, *const u64, *const u64) -> Hresult,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64, *const u64) -> Hresult,
}

#[repr(C)]
struct PasswordVtbl {
    unknown: UnknownVtbl,
    get: unsafe extern "system" fn(*mut c_void, *mut Bstr) -> Hresult,
}

#[repr(C)]
struct VolumeVtbl {
    unknown: UnknownVtbl,
    property: unsafe extern "system" fn(*mut c_void, u32, *mut PropVariant) -> Hresult,
    stream: unsafe extern "system" fn(*mut c_void, *const WChar, *mut *mut c_void) -> Hresult,
}

unsafe extern "system" fn open_progress(_: *mut c_void, _: *const u64, _: *const u64) -> Hresult {
    S_OK
}

unsafe extern "system" fn open_password(this: *mut c_void, out: *mut Bstr) -> Hresult {
    let me = data::<OpenCallback, 1>(this);
    me.asked.store(true, Ordering::Relaxed);
    match &me.password {
        Some(p) => {
            *out = me.strings.alloc(p);
            S_OK
        }
        None => E_ABORT,
    }
}

unsafe extern "system" fn volume_property(this: *mut c_void, prop: u32, value: *mut PropVariant) -> Hresult {
    let me = data::<OpenCallback, 2>(this);
    let value = &mut *value;
    value.vt = VT_EMPTY;
    if prop == KPID_NAME {
        value.set(VT_BSTR, me.strings.alloc(&file_name(&me.first)) as usize as u64);
    }
    S_OK
}

/// 7-Zip asks for the other parts of a split archive by name.
unsafe extern "system" fn volume_stream(this: *mut c_void, name: *const WChar, out: *mut *mut c_void) -> Hresult {
    let me = data::<OpenCallback, 2>(this);
    *out = std::ptr::null_mut();
    let mut len = 0;
    while *name.add(len) != 0 {
        len += 1;
    }
    let units = std::slice::from_raw_parts(name, len);
    #[cfg(windows)]
    let name = String::from_utf16_lossy(units);
    #[cfg(not(windows))]
    let name: String = units.iter().filter_map(|&c| char::from_u32(c)).collect();
    // Only siblings of the first volume.
    if name.contains(['/', '\\', ':']) || name == ".." {
        return S_FALSE;
    }
    match File::open(me.first.with_file_name(name)) {
        Ok(f) => {
            *out = ComRef::new(Input(FileStream(Mutex::new(f)))).into_raw(0);
            S_OK
        }
        Err(_) => S_FALSE,
    }
}

impl ComClass for OpenCallback {
    fn vtables() -> [*const c_void; SLOTS] {
        const OPEN: OpenVtbl = OpenVtbl { unknown: unknown::<OpenCallback, 0>(), set_total: open_progress, set_completed: open_progress };
        const PASSWORD: PasswordVtbl = PasswordVtbl { unknown: unknown::<OpenCallback, 1>(), get: open_password };
        const VOLUME: VolumeVtbl = VolumeVtbl { unknown: unknown::<OpenCallback, 2>(), property: volume_property, stream: volume_stream };
        [
            (&OPEN as *const OpenVtbl).cast(),
            (&PASSWORD as *const PasswordVtbl).cast(),
            (&VOLUME as *const VolumeVtbl).cast(),
        ]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        match *iid {
            IID_OPEN_CALLBACK => Some(0),
            IID_GET_PASSWORD => Some(1),
            IID_VOLUME_CALLBACK => Some(2),
            _ => None,
        }
    }
}

// ---- Extract callback ----

/// The file currently being written.
struct Pending {
    sink: Arc<Mutex<Option<File>>>,
    partial: PathBuf,
    target: PathBuf,
    modified: Option<std::time::SystemTime>,
}

#[derive(Default)]
struct ExtractState {
    pending: Option<Pending>,
    name: String,
    encrypted: bool,
    password_missing: bool,
    wrong_password: bool,
    report: ExtractReport,
}

impl ExtractState {
    /// Closes and removes an unfinished file.
    fn discard(&mut self) {
        if let Some(p) = self.pending.take() {
            if let Ok(mut f) = p.sink.lock() {
                *f = None;
            }
            let _ = fs::remove_file(p.partial);
        }
    }
    fn fail(&mut self, why: impl Into<String>) {
        self.report.failed.push((self.name.clone(), why.into()));
    }
}

struct ExtractCallback {
    strings: Strings,
    control: Arc<Control>,
    state: Arc<Mutex<ExtractState>>,
    entries: Vec<Entry>,
    /// `None` when testing.
    destination: Option<PathBuf>,
    overwrite: Overwrite,
    password: Option<String>,
    zone: Option<Vec<u8>>,
}

#[repr(C)]
struct ExtractVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, u64) -> Hresult,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64) -> Hresult,
    get_stream: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void, i32) -> Hresult,
    prepare: unsafe extern "system" fn(*mut c_void, i32) -> Hresult,
    result: unsafe extern "system" fn(*mut c_void, i32) -> Hresult,
}

unsafe extern "system" fn extract_total(this: *mut c_void, total: u64) -> Hresult {
    data::<ExtractCallback, 0>(this).control.total.store(total, Ordering::Relaxed);
    S_OK
}

unsafe extern "system" fn extract_completed(this: *mut c_void, done: *const u64) -> Hresult {
    let me = data::<ExtractCallback, 0>(this);
    if !done.is_null() {
        me.control.done.store(*done, Ordering::Relaxed);
    }
    if me.control.cancelled() { E_ABORT } else { S_OK }
}

unsafe extern "system" fn extract_stream(this: *mut c_void, index: u32, out: *mut *mut c_void, mode: i32) -> Hresult {
    let me = data::<ExtractCallback, 0>(this);
    *out = std::ptr::null_mut();
    if me.control.cancelled() {
        return E_ABORT;
    }
    let Some(entry) = me.entries.get(index as usize) else { return E_FAIL };
    let Ok(mut state) = me.state.lock() else { return E_FAIL };
    state.discard();
    entry.path.clone_into(&mut state.name);
    state.encrypted = entry.encrypted;
    me.control.set_current(&entry.path);
    let Some(root) = me.destination.as_ref().filter(|_| mode == 0) else { return S_OK };

    let Some(relative) = safety::sanitize(&entry.path) else {
        state.fail("Blocked: the name points outside the destination folder.");
        return S_OK;
    };
    if safety::crosses_link(root, &relative) {
        state.fail("Blocked: the path goes through a link.");
        return S_OK;
    }
    let target = root.join(&relative);
    if entry.is_dir {
        if let Err(e) = fs::create_dir_all(&target) {
            state.fail(e.to_string());
        }
        return S_OK;
    }
    if me.overwrite == Overwrite::Skip && target.exists() {
        state.report.skipped += 1;
        return S_OK;
    }
    let parent = target.parent().unwrap_or(root);
    if let Err(e) = fs::create_dir_all(parent) {
        state.fail(e.to_string());
        return S_OK;
    }
    // Write beside the target, then rename, so a failure never damages an existing file.
    let partial = safety::unique_path(&parent.join(format!(".bloom-{}-{index}.partial", std::process::id())));
    let file = match OpenOptions::new().write(true).create_new(true).open(&partial) {
        Ok(f) => f,
        Err(e) => {
            state.fail(e.to_string());
            return S_OK;
        }
    };
    let sink = Arc::new(Mutex::new(Some(file)));
    state.pending = Some(Pending { sink: sink.clone(), partial, target, modified: entry.modified });
    let writer = ComRef::new(Output { sink, left: AtomicU64::new(entry.size.unwrap_or(u64::MAX)) });
    *out = writer.into_raw(0);
    S_OK
}

unsafe extern "system" fn extract_prepare(_: *mut c_void, _: i32) -> Hresult {
    S_OK
}

unsafe extern "system" fn extract_result(this: *mut c_void, result: i32) -> Hresult {
    let me = data::<ExtractCallback, 0>(this);
    let Ok(mut state) = me.state.lock() else { return E_FAIL };
    if result != 0 {
        // With encrypted data, a bad checksum almost always means a bad password.
        if result == 9 || (state.encrypted && (result == 2 || result == 3)) {
            state.wrong_password = true;
        }
        state.discard();
        let why = match result {
            1 => "Compression method not supported.",
            2 => "The data is damaged.",
            3 => "Checksum mismatch.",
            5 => "Unexpected end of data. A part may be missing.",
            9 => "Wrong password.",
            _ => "Could not be extracted.",
        };
        state.fail(why);
        return S_OK;
    }
    let Some(p) = state.pending.take() else { return S_OK };
    if let Ok(mut guard) = p.sink.lock() {
        if let Some(file) = guard.take() {
            if let Some(time) = p.modified {
                let _ = file.set_modified(time);
            }
        }
    }
    let target = if me.overwrite == Overwrite::KeepBoth { safety::unique_path(&p.target) } else { p.target };
    match fs::rename(&p.partial, &target) {
        Ok(()) => {
            state.report.files += 1;
            if let Some(zone) = &me.zone {
                let mut stream = target.into_os_string();
                stream.push(":Zone.Identifier");
                // Not every filesystem has alternate streams.
                let _ = fs::write(stream, zone);
            }
        }
        Err(e) => {
            let _ = fs::remove_file(&p.partial);
            state.fail(e.to_string());
        }
    }
    S_OK
}

unsafe extern "system" fn extract_password(this: *mut c_void, out: *mut Bstr) -> Hresult {
    let me = data::<ExtractCallback, 1>(this);
    match &me.password {
        Some(p) => {
            *out = me.strings.alloc(p);
            S_OK
        }
        None => {
            if let Ok(mut s) = me.state.lock() {
                s.password_missing = true;
            }
            E_ABORT
        }
    }
}

impl ComClass for ExtractCallback {
    fn vtables() -> [*const c_void; SLOTS] {
        const MAIN: ExtractVtbl = ExtractVtbl {
            unknown: unknown::<ExtractCallback, 0>(),
            set_total: extract_total,
            set_completed: extract_completed,
            get_stream: extract_stream,
            prepare: extract_prepare,
            result: extract_result,
        };
        const PASSWORD: PasswordVtbl = PasswordVtbl { unknown: unknown::<ExtractCallback, 1>(), get: extract_password };
        let main = (&MAIN as *const ExtractVtbl).cast();
        [main, (&PASSWORD as *const PasswordVtbl).cast(), main]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        match *iid {
            IID_EXTRACT_CALLBACK | IID_PROGRESS => Some(0),
            IID_GET_PASSWORD => Some(1),
            _ => None,
        }
    }
}

// ---- Output file ----

struct Output {
    sink: Arc<Mutex<Option<File>>>,
    /// Bytes the entry may still write, so it can't exceed its declared size.
    left: AtomicU64,
}

#[repr(C)]
struct SeqOutVtbl {
    unknown: UnknownVtbl,
    write: unsafe extern "system" fn(*mut c_void, *const u8, u32, *mut u32) -> Hresult,
}

unsafe extern "system" fn sink_write(this: *mut c_void, buf: *const u8, size: u32, done: *mut u32) -> Hresult {
    let me = data::<Output, 0>(this);
    let buf: &[u8] = if size == 0 { &[] } else { std::slice::from_raw_parts(buf, size as usize) };
    let left = me.left.load(Ordering::Relaxed);
    if u64::from(size) > left {
        return E_FAIL;
    }
    me.left.store(left - u64::from(size), Ordering::Relaxed);
    let Ok(mut guard) = me.sink.lock() else { return E_FAIL };
    let Some(file) = guard.as_mut() else { return E_FAIL };
    if file.write_all(buf).is_err() {
        return E_FAIL;
    }
    if !done.is_null() {
        *done = size;
    }
    S_OK
}

impl ComClass for Output {
    fn vtables() -> [*const c_void; SLOTS] {
        const V: SeqOutVtbl = SeqOutVtbl { unknown: unknown::<Output, 0>(), write: sink_write };
        let p = (&V as *const SeqOutVtbl).cast();
        [p; SLOTS]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        (*iid == IID_SEQ_OUT).then_some(0)
    }
}
