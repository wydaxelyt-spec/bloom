//! Creating 7z and ZIP archives.
use crate::com::*;
use crate::ffi::*;
use crate::library::{Library, Strings};
use crate::{safety, Control, Error, Result};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateFormat {
    SevenZ,
    Zip,
}

impl CreateFormat {
    pub fn extension(self) -> &'static str {
        match self {
            CreateFormat::SevenZ => "7z",
            CreateFormat::Zip => "zip",
        }
    }
}

pub struct CreateOptions {
    pub output: PathBuf,
    pub inputs: Vec<PathBuf>,
    pub format: CreateFormat,
    /// 0 (store) to 9 (smallest).
    pub level: u32,
    pub password: Option<String>,
}

struct Item {
    name: String,
    path: PathBuf,
    is_dir: bool,
    size: u64,
    modified: u64,
}

fn gather(path: &Path, name: String, skip: &Path, out: &mut Vec<Item>) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    // Links are left out so an archive never pulls in files from elsewhere.
    if meta.file_type().is_symlink() || path == skip {
        return Ok(());
    }
    let is_dir = meta.is_dir();
    out.push(Item {
        name: name.clone(),
        path: path.to_path_buf(),
        is_dir,
        size: if is_dir { 0 } else { meta.len() },
        modified: meta.modified().map_or(0, system_to_filetime),
    });
    if is_dir {
        let mut children = fs::read_dir(path)?.collect::<std::io::Result<Vec<_>>>()?;
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let child_name = format!("{name}/{}", child.file_name().to_string_lossy());
            gather(&child.path(), child_name, skip, out)?;
        }
    }
    Ok(())
}

/// Writes a new archive and returns its path. An existing file is never replaced.
pub fn create(lib: &Library, options: &CreateOptions, control: &Arc<Control>) -> Result<PathBuf> {
    let format = lib
        .formats
        .iter()
        .find(|f| f.can_write && f.name.eq_ignore_ascii_case(options.format.extension()))
        .ok_or(Error::Unsupported)?;
    let output = safety::unique_path(&options.output);
    let parent = output.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    let partial = safety::unique_path(&parent.join(format!(".bloom-{}-new.partial", std::process::id())));

    let mut items = Vec::new();
    for input in &options.inputs {
        let input = input.canonicalize()?;
        let name = input.file_name().ok_or_else(|| Error::Engine("Choose files or folders, not a whole drive.".into()))?;
        let name = name.to_string_lossy().into_owned();
        gather(&input, name, &partial, &mut items)?;
    }
    if items.is_empty() {
        return Err(Error::Engine("There is nothing to compress.".into()));
    }

    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&partial)?;
    let result = write_archive(lib, &format.class_id, options, items, file, control);
    let result = result.and_then(|()| {
        let output = safety::unique_path(&output);
        fs::rename(&partial, &output)?;
        Ok(output)
    });
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

fn write_archive(
    lib: &Library,
    class_id: &Guid,
    options: &CreateOptions,
    items: Vec<Item>,
    file: File,
    control: &Arc<Control>,
) -> Result<()> {
    let handle = lib.create_object(class_id, &IID_OUT_ARCHIVE).ok_or(Error::Unsupported)?;
    control.total.store(0, Ordering::Relaxed);
    control.done.store(0, Ordering::Relaxed);
    let count = u32::try_from(items.len()).map_err(|_| Error::Engine("Too many files.".into()))?;
    let failure = Arc::new(Mutex::new(None));
    let callback = ComRef::new(UpdateCallback {
        strings: lib.strings,
        control: control.clone(),
        items,
        password: options.password.clone().filter(|p| !p.is_empty()),
        failure: failure.clone(),
    });
    let stream = ComRef::new(ArchiveOutput(FileStream(Mutex::new(file))));
    // SAFETY: handle is an IOutArchive that we release before returning.
    let hr = unsafe {
        set_properties(lib, handle, options);
        let vtbl = *handle.cast::<*const OutArchiveVtbl>();
        let hr = ((*vtbl).update)(handle, stream.ptr(0), count, callback.ptr(0));
        release_foreign(handle);
        hr
    };
    if control.cancelled() {
        return Err(Error::Cancelled);
    }
    if let Some(why) = failure.lock().ok().and_then(|mut f| f.take()) {
        return Err(Error::Engine(why));
    }
    if hr != S_OK {
        return Err(Error::Engine(format!("Compression failed (code {:#010x}).", hr as u32)));
    }
    Ok(())
}

unsafe fn set_properties(lib: &Library, handle: *mut c_void, options: &CreateOptions) {
    let unknown = *handle.cast::<*const UnknownVtbl>();
    let mut props = std::ptr::null_mut();
    if ((*unknown).query)(handle, &IID_SET_PROPERTIES, &mut props) != S_OK {
        return;
    }
    let wide = |s: &str| -> Vec<WChar> {
        #[cfg(windows)]
        return s.encode_utf16().chain([0]).collect();
        #[cfg(not(windows))]
        return s.chars().map(u32::from).chain([0]).collect();
    };
    let mut names = vec![wide("x")];
    let mut values = vec![PropVariant::empty()];
    values[0].set(VT_UI4, u64::from(options.level.min(9)));
    if options.password.as_ref().is_some_and(|p| !p.is_empty()) {
        // 7z: hide file names too. ZIP: AES instead of the weak legacy cipher.
        let (name, value) = match options.format {
            CreateFormat::SevenZ => ("he", "on"),
            CreateFormat::Zip => ("em", "AES256"),
        };
        names.push(wide(name));
        let mut v = PropVariant::empty();
        v.set(VT_BSTR, lib.strings.alloc(value) as usize as u64);
        values.push(v);
    }
    let pointers: Vec<*const WChar> = names.iter().map(|n| n.as_ptr()).collect();
    let vtbl = *props.cast::<*const SetPropertiesVtbl>();
    ((*vtbl).set)(props, pointers.as_ptr(), values.as_ptr(), values.len() as u32);
    for v in &mut values {
        lib.strings.clear(v);
    }
    release_foreign(props);
}

struct UpdateCallback {
    strings: Strings,
    control: Arc<Control>,
    items: Vec<Item>,
    password: Option<String>,
    failure: Arc<Mutex<Option<String>>>,
}

#[repr(C)]
struct UpdateVtbl {
    unknown: UnknownVtbl,
    set_total: unsafe extern "system" fn(*mut c_void, u64) -> Hresult,
    set_completed: unsafe extern "system" fn(*mut c_void, *const u64) -> Hresult,
    info: unsafe extern "system" fn(*mut c_void, u32, *mut i32, *mut i32, *mut u32) -> Hresult,
    property: unsafe extern "system" fn(*mut c_void, u32, u32, *mut PropVariant) -> Hresult,
    stream: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> Hresult,
    result: unsafe extern "system" fn(*mut c_void, i32) -> Hresult,
}

#[repr(C)]
struct Password2Vtbl {
    unknown: UnknownVtbl,
    get: unsafe extern "system" fn(*mut c_void, *mut i32, *mut Bstr) -> Hresult,
}

unsafe extern "system" fn update_total(this: *mut c_void, total: u64) -> Hresult {
    data::<UpdateCallback, 0>(this).control.total.store(total, Ordering::Relaxed);
    S_OK
}

unsafe extern "system" fn update_completed(this: *mut c_void, done: *const u64) -> Hresult {
    let me = data::<UpdateCallback, 0>(this);
    if !done.is_null() {
        me.control.done.store(*done, Ordering::Relaxed);
    }
    if me.control.cancelled() { E_ABORT } else { S_OK }
}

unsafe extern "system" fn update_info(_: *mut c_void, _: u32, new_data: *mut i32, new_props: *mut i32, index_in_archive: *mut u32) -> Hresult {
    if !new_data.is_null() {
        *new_data = 1;
    }
    if !new_props.is_null() {
        *new_props = 1;
    }
    if !index_in_archive.is_null() {
        *index_in_archive = u32::MAX;
    }
    S_OK
}

unsafe extern "system" fn update_property(this: *mut c_void, index: u32, prop: u32, value: *mut PropVariant) -> Hresult {
    let me = data::<UpdateCallback, 0>(this);
    let value = &mut *value;
    value.vt = VT_EMPTY;
    if prop == KPID_IS_ANTI {
        value.set(VT_BOOL, 0);
        return S_OK;
    }
    let Some(item) = me.items.get(index as usize) else { return E_FAIL };
    match prop {
        KPID_PATH => value.set(VT_BSTR, me.strings.alloc(&item.name) as usize as u64),
        KPID_IS_DIR => value.set(VT_BOOL, if item.is_dir { 0xFFFF } else { 0 }),
        KPID_SIZE => value.set(VT_UI8, item.size),
        KPID_MTIME => value.set(VT_FILETIME, item.modified),
        KPID_ATTRIB => value.set(VT_UI4, if item.is_dir { 0x10 } else { 0x20 }),
        _ => {}
    }
    S_OK
}

unsafe extern "system" fn update_stream(this: *mut c_void, index: u32, out: *mut *mut c_void) -> Hresult {
    let me = data::<UpdateCallback, 0>(this);
    *out = std::ptr::null_mut();
    if me.control.cancelled() {
        return E_ABORT;
    }
    let Some(item) = me.items.get(index as usize) else { return E_FAIL };
    me.control.set_current(&item.name);
    if item.is_dir {
        return S_OK;
    }
    match File::open(&item.path) {
        Ok(f) => {
            *out = ComRef::new(Input(FileStream(Mutex::new(f)))).into_raw(0);
            S_OK
        }
        Err(e) => {
            if let Ok(mut failure) = me.failure.lock() {
                *failure = Some(format!("Couldn't read {}: {e}", item.name));
            }
            E_FAIL
        }
    }
}

unsafe extern "system" fn update_result(_: *mut c_void, _: i32) -> Hresult {
    S_OK
}

unsafe extern "system" fn update_password(this: *mut c_void, defined: *mut i32, out: *mut Bstr) -> Hresult {
    let me = data::<UpdateCallback, 1>(this);
    *defined = i32::from(me.password.is_some());
    *out = me.strings.alloc(me.password.as_deref().unwrap_or(""));
    S_OK
}

impl ComClass for UpdateCallback {
    fn vtables() -> [*const c_void; SLOTS] {
        const MAIN: UpdateVtbl = UpdateVtbl {
            unknown: unknown::<UpdateCallback, 0>(),
            set_total: update_total,
            set_completed: update_completed,
            info: update_info,
            property: update_property,
            stream: update_stream,
            result: update_result,
        };
        const PASSWORD: Password2Vtbl = Password2Vtbl { unknown: unknown::<UpdateCallback, 1>(), get: update_password };
        let main = (&MAIN as *const UpdateVtbl).cast();
        [main, (&PASSWORD as *const Password2Vtbl).cast(), main]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        match *iid {
            IID_UPDATE_CALLBACK | IID_PROGRESS => Some(0),
            IID_GET_PASSWORD2 => Some(1),
            _ => None,
        }
    }
}
