//! Binary layouts from 7-Zip's headers (CPP/7zip/IStream.h, Archive/IArchive.h).
use std::ffi::c_void;

pub type Hresult = i32;
pub const S_OK: Hresult = 0;
pub const S_FALSE: Hresult = 1;
pub const E_NOINTERFACE: Hresult = 0x8000_4002_u32 as i32;
pub const E_ABORT: Hresult = 0x8000_4004_u32 as i32;
pub const E_FAIL: Hresult = 0x8000_4005_u32 as i32;

#[cfg(windows)]
pub type WChar = u16;
#[cfg(not(windows))]
pub type WChar = u32;
pub type Bstr = *mut WChar;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Guid {
    pub d1: u32,
    pub d2: u16,
    pub d3: u16,
    pub d4: [u8; 8],
}

const fn iface(group: u8, sub: u8) -> Guid {
    Guid { d1: 0x2317_0F69, d2: 0x40C1, d3: 0x278A, d4: [0, 0, 0, group, 0, sub, 0, 0] }
}

pub const IID_IUNKNOWN: Guid = Guid { d1: 0, d2: 0, d3: 0, d4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46] };
pub const IID_PROGRESS: Guid = iface(0, 5);
pub const IID_SEQ_IN: Guid = iface(3, 1);
pub const IID_SEQ_OUT: Guid = iface(3, 2);
pub const IID_IN_STREAM: Guid = iface(3, 3);
pub const IID_OUT_STREAM: Guid = iface(3, 4);
pub const IID_GET_PASSWORD: Guid = iface(5, 0x10);
pub const IID_GET_PASSWORD2: Guid = iface(5, 0x11);
pub const IID_SET_PROPERTIES: Guid = iface(6, 0x03);
pub const IID_OPEN_CALLBACK: Guid = iface(6, 0x10);
pub const IID_EXTRACT_CALLBACK: Guid = iface(6, 0x20);
pub const IID_VOLUME_CALLBACK: Guid = iface(6, 0x30);
pub const IID_IN_ARCHIVE: Guid = iface(6, 0x60);
pub const IID_UPDATE_CALLBACK: Guid = iface(6, 0x80);
pub const IID_OUT_ARCHIVE: Guid = iface(6, 0xA0);

pub const VT_EMPTY: u16 = 0;
pub const VT_BSTR: u16 = 8;
pub const VT_BOOL: u16 = 11;
pub const VT_UI4: u16 = 19;
pub const VT_UI8: u16 = 21;
pub const VT_FILETIME: u16 = 64;

pub const KPID_PATH: u32 = 3;
pub const KPID_NAME: u32 = 4;
pub const KPID_IS_DIR: u32 = 6;
pub const KPID_SIZE: u32 = 7;
pub const KPID_PACK_SIZE: u32 = 8;
pub const KPID_ATTRIB: u32 = 9;
pub const KPID_MTIME: u32 = 12;
pub const KPID_ENCRYPTED: u32 = 15;
pub const KPID_IS_ANTI: u32 = 21;

/// PROPVARIANT: 8 bytes of header, then a union that holds two pointers on Windows.
#[repr(C)]
pub struct PropVariant {
    pub vt: u16,
    reserved: [u16; 3],
    #[cfg(windows)]
    pub data: [u64; 2],
    #[cfg(not(windows))]
    pub data: [u64; 1],
}

impl PropVariant {
    pub fn empty() -> Self {
        // SAFETY: all-zero is a valid VT_EMPTY value.
        unsafe { std::mem::zeroed() }
    }
    pub fn set(&mut self, vt: u16, value: u64) {
        self.vt = vt;
        self.data[0] = value;
    }
}

/// The three IUnknown slots that start every vtable.
#[repr(C)]
pub struct UnknownVtbl {
    pub query: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> Hresult,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct InArchiveVtbl {
    pub unknown: UnknownVtbl,
    pub open: unsafe extern "system" fn(*mut c_void, *mut c_void, *const u64, *mut c_void) -> Hresult,
    pub close: unsafe extern "system" fn(*mut c_void) -> Hresult,
    pub count: unsafe extern "system" fn(*mut c_void, *mut u32) -> Hresult,
    pub property: unsafe extern "system" fn(*mut c_void, u32, u32, *mut PropVariant) -> Hresult,
    pub extract: unsafe extern "system" fn(*mut c_void, *const u32, u32, i32, *mut c_void) -> Hresult,
}

#[repr(C)]
pub struct OutArchiveVtbl {
    pub unknown: UnknownVtbl,
    pub update: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) -> Hresult,
}

#[repr(C)]
pub struct SetPropertiesVtbl {
    pub unknown: UnknownVtbl,
    pub set: unsafe extern "system" fn(*mut c_void, *const *const WChar, *const PropVariant, u32) -> Hresult,
}

/// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const EPOCH_GAP: u64 = 11_644_473_600;

pub fn filetime_to_system(ft: u64) -> Option<std::time::SystemTime> {
    let secs = (ft / 10_000_000).checked_sub(EPOCH_GAP)?;
    let nanos = (ft % 10_000_000) as u32 * 100;
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs, nanos))
}

pub fn system_to_filetime(t: std::time::SystemTime) -> u64 {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() + EPOCH_GAP) * 10_000_000 + u64::from(d.subsec_nanos()) / 100
}
