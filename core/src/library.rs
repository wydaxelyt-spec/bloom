//! Loads 7-Zip's library and lists the formats it offers.
use crate::ffi::*;
use crate::{Error, Result};
use std::ffi::c_void;
use std::path::Path;

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    }
    #[link(name = "oleaut32")]
    extern "system" {
        pub fn SysAllocStringLen(s: *const u16, len: u32) -> *mut u16;
        pub fn SysStringByteLen(s: *mut u16) -> u32;
        pub fn SysFreeString(s: *mut u16);
    }
    pub unsafe fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        LoadLibraryW(wide.as_ptr())
    }
    pub unsafe fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
        let name = format!("{name}\0");
        GetProcAddress(module, name.as_ptr())
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::os::unix::ffi::OsStrExt;
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(name: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    pub unsafe fn open(path: &std::path::Path) -> *mut c_void {
        match CString::new(path.as_os_str().as_bytes()) {
            Ok(p) => dlopen(p.as_ptr(), 2), // RTLD_NOW
            Err(_) => std::ptr::null_mut(),
        }
    }
    pub unsafe fn symbol(module: *mut c_void, name: &str) -> *mut c_void {
        match CString::new(name) {
            Ok(n) => dlsym(module, n.as_ptr()),
            Err(_) => std::ptr::null_mut(),
        }
    }
}

type CreateObjectFn = unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> Hresult;
type CountFn = unsafe extern "system" fn(*mut u32) -> Hresult;
type PropFn = unsafe extern "system" fn(u32, u32, *mut PropVariant) -> Hresult;
type AllocFn = unsafe extern "system" fn(*const WChar, u32) -> Bstr;
type LenFn = unsafe extern "system" fn(Bstr) -> u32;
type FreeFn = unsafe extern "system" fn(Bstr);

/// BSTR functions must come from the same allocator the library uses.
#[derive(Clone, Copy)]
pub(crate) struct Strings {
    alloc: AllocFn,
    byte_len: LenFn,
    free: FreeFn,
}

impl Strings {
    pub fn alloc(&self, s: &str) -> Bstr {
        #[cfg(windows)]
        let wide: Vec<WChar> = s.encode_utf16().collect();
        #[cfg(not(windows))]
        let wide: Vec<WChar> = s.chars().map(u32::from).collect();
        // SAFETY: pointer and length describe `wide`.
        unsafe { (self.alloc)(wide.as_ptr(), wide.len() as u32) }
    }

    unsafe fn bytes(&self, s: Bstr) -> Vec<u8> {
        if s.is_null() {
            return Vec::new();
        }
        std::slice::from_raw_parts(s.cast::<u8>(), (self.byte_len)(s) as usize).to_vec()
    }

    unsafe fn text(&self, s: Bstr) -> String {
        if s.is_null() {
            return String::new();
        }
        let len = (self.byte_len)(s) as usize / std::mem::size_of::<WChar>();
        let units = std::slice::from_raw_parts(s, len);
        #[cfg(windows)]
        return String::from_utf16_lossy(units);
        #[cfg(not(windows))]
        return units.iter().map(|&c| char::from_u32(c).unwrap_or('\u{FFFD}')).collect();
    }

    /// Frees the string inside a variant the library filled in.
    pub fn clear(&self, v: &mut PropVariant) {
        if v.vt == VT_BSTR {
            // SAFETY: a VT_BSTR variant holds a BSTR from this allocator.
            unsafe { (self.free)(v.data[0] as usize as Bstr) };
        }
        v.vt = VT_EMPTY;
    }

    pub fn read_text(&self, v: &PropVariant) -> Option<String> {
        // SAFETY: checked tag.
        (v.vt == VT_BSTR).then(|| unsafe { self.text(v.data[0] as usize as Bstr) })
    }

    fn read_bytes(&self, v: &PropVariant) -> Vec<u8> {
        if v.vt != VT_BSTR {
            return Vec::new();
        }
        // SAFETY: checked tag.
        unsafe { self.bytes(v.data[0] as usize as Bstr) }
    }
}

pub(crate) struct Format {
    pub name: String,
    pub extensions: Vec<String>,
    pub class_id: Guid,
    pub signatures: Vec<Vec<u8>>,
    pub signature_offset: usize,
    pub can_write: bool,
}

pub struct Library {
    create_object: CreateObjectFn,
    pub(crate) strings: Strings,
    pub(crate) formats: Vec<Format>,
}

impl Library {
    /// Loads the library from an explicit path. It stays loaded for the life of the process.
    pub fn load(path: &Path) -> Result<Library> {
        // A bare name would let the loader search other folders for a planted copy.
        let path = path.canonicalize().map_err(|e| Error::Library(format!("{}: {e}", path.display())))?;
        // SAFETY: each symbol is converted to the signature declared in 7-Zip's headers.
        unsafe {
            let module = sys::open(&path);
            if module.is_null() {
                return Err(Error::Library(format!("cannot load {}", path.display())));
            }
            macro_rules! export {
                ($name:literal, $ty:ty) => {{
                    let p = sys::symbol(module, $name);
                    if p.is_null() {
                        return Err(Error::Library(concat!("missing export ", $name).into()));
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            let create_object = export!("CreateObject", CreateObjectFn);
            let count_fn = export!("GetNumberOfFormats", CountFn);
            let prop_fn = export!("GetHandlerProperty2", PropFn);
            #[cfg(windows)]
            let strings = Strings { alloc: sys::SysAllocStringLen, byte_len: sys::SysStringByteLen, free: sys::SysFreeString };
            #[cfg(not(windows))]
            let strings = Strings {
                alloc: export!("SysAllocStringLen", AllocFn),
                byte_len: export!("SysStringByteLen", LenFn),
                free: export!("SysFreeString", FreeFn),
            };

            let mut count = 0;
            count_fn(&mut count);
            let mut formats = Vec::new();
            for i in 0..count {
                let get = |prop: u32| {
                    let mut v = PropVariant::empty();
                    prop_fn(i, prop, &mut v);
                    v
                };
                let text = |prop| {
                    let mut v = get(prop);
                    let s = strings.read_text(&v).unwrap_or_default();
                    strings.clear(&mut v);
                    s
                };
                let bytes = |prop| {
                    let mut v = get(prop);
                    let b = strings.read_bytes(&v);
                    strings.clear(&mut v);
                    b
                };
                let id = bytes(1);
                if id.len() != 16 {
                    continue;
                }
                let class_id = Guid {
                    d1: u32::from_le_bytes([id[0], id[1], id[2], id[3]]),
                    d2: u16::from_le_bytes([id[4], id[5]]),
                    d3: u16::from_le_bytes([id[6], id[7]]),
                    d4: id[8..16].try_into().unwrap_or_default(),
                };
                let mut signatures = Vec::new();
                let single = bytes(6);
                if !single.is_empty() {
                    signatures.push(single);
                }
                // Multi-signatures are packed as length, bytes, length, bytes...
                let multi = bytes(7);
                let mut at = 0;
                while at < multi.len() {
                    let n = multi[at] as usize;
                    if let Some(sig) = multi.get(at + 1..at + 1 + n) {
                        signatures.push(sig.to_vec());
                    }
                    at += 1 + n;
                }
                let update = get(4);
                let offset = get(8);
                formats.push(Format {
                    name: text(0),
                    extensions: text(2).split_whitespace().map(str::to_lowercase).collect(),
                    class_id,
                    signatures,
                    signature_offset: if offset.vt == VT_UI4 { offset.data[0] as u32 as usize } else { 0 },
                    can_write: update.vt == VT_BOOL && update.data[0] as u16 != 0,
                });
            }
            Ok(Library { create_object, strings, formats })
        }
    }

    pub fn format_names(&self) -> Vec<&str> {
        self.formats.iter().map(|f| f.name.as_str()).collect()
    }

    pub(crate) fn create_object(&self, class_id: &Guid, iid: &Guid) -> Option<*mut c_void> {
        let mut out = std::ptr::null_mut();
        // SAFETY: both GUIDs are valid and `out` receives an owned reference.
        let hr = unsafe { (self.create_object)(class_id, iid, &mut out) };
        (hr == S_OK && !out.is_null()).then_some(out)
    }
}
