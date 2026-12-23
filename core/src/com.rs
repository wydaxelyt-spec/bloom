//! Minimal COM objects: the streams and callbacks 7-Zip calls back into.
use crate::ffi::*;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering};

pub const SLOTS: usize = 3;

pub trait ComClass: Sized + Send + Sync {
    /// One vtable pointer per interface; unused slots repeat the first.
    fn vtables() -> [*const c_void; SLOTS];
    /// Which slot answers for an interface.
    fn slot(iid: &Guid) -> Option<usize>;
}

#[repr(C)]
struct Object<T> {
    vtables: [*const c_void; SLOTS],
    refs: AtomicU32,
    data: T,
}

/// Our own reference to a COM object. Dropping it releases that reference.
pub struct ComRef<T: ComClass>(*mut Object<T>);

impl<T: ComClass> ComRef<T> {
    pub fn new(data: T) -> Self {
        ComRef(Box::into_raw(Box::new(Object { vtables: T::vtables(), refs: AtomicU32::new(1), data })))
    }
    pub fn ptr(&self, slot: usize) -> *mut c_void {
        // SAFETY: the object is alive while `self` holds a reference.
        unsafe { std::ptr::addr_of_mut!((*self.0).vtables[slot]).cast() }
    }
    /// Passes ownership of the reference to the caller.
    pub fn into_raw(self, slot: usize) -> *mut c_void {
        let p = self.ptr(slot);
        std::mem::forget(self);
        p
    }
}

impl<T: ComClass> Drop for ComRef<T> {
    fn drop(&mut self) {
        // SAFETY: releases the reference this value owns.
        unsafe { release::<T, 0>(self.ptr(0)) };
    }
}

unsafe fn object<T, const SLOT: usize>(this: *mut c_void) -> *mut Object<T> {
    this.cast::<*const c_void>().sub(SLOT).cast()
}

/// # Safety
/// `this` must be slot `SLOT` of a live `Object<T>`.
pub unsafe fn data<'a, T, const SLOT: usize>(this: *mut c_void) -> &'a T {
    &(*object::<T, SLOT>(this)).data
}

unsafe extern "system" fn query<T: ComClass, const SLOT: usize>(this: *mut c_void, iid: *const Guid, out: *mut *mut c_void) -> Hresult {
    let obj = object::<T, SLOT>(this);
    let slot = if *iid == IID_IUNKNOWN { Some(0) } else { T::slot(&*iid) };
    match slot {
        Some(s) => {
            (*obj).refs.fetch_add(1, Ordering::Relaxed);
            *out = std::ptr::addr_of_mut!((*obj).vtables[s]).cast();
            S_OK
        }
        None => {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref<T: ComClass, const SLOT: usize>(this: *mut c_void) -> u32 {
    (*object::<T, SLOT>(this)).refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn release<T: ComClass, const SLOT: usize>(this: *mut c_void) -> u32 {
    let obj = object::<T, SLOT>(this);
    let left = (*obj).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        drop(Box::from_raw(obj));
    }
    left
}

pub const fn unknown<T: ComClass, const SLOT: usize>() -> UnknownVtbl {
    UnknownVtbl { query: query::<T, SLOT>, add_ref: add_ref::<T, SLOT>, release: release::<T, SLOT> }
}

/// Releases a reference to an object that lives inside the library.
///
/// # Safety
/// `p` must be an interface pointer we own a reference to.
pub unsafe fn release_foreign(p: *mut c_void) {
    let vtbl = *p.cast::<*const UnknownVtbl>();
    ((*vtbl).release)(p);
}

// ---- Streams ----

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Mutex;

/// Read + seek + write access to a file (IInStream and IOutStream).
pub struct FileStream(pub Mutex<File>);

#[repr(C)]
struct InStreamVtbl {
    unknown: UnknownVtbl,
    read: unsafe extern "system" fn(*mut c_void, *mut u8, u32, *mut u32) -> Hresult,
    seek: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> Hresult,
}

#[repr(C)]
struct OutStreamVtbl {
    unknown: UnknownVtbl,
    write: unsafe extern "system" fn(*mut c_void, *const u8, u32, *mut u32) -> Hresult,
    seek: unsafe extern "system" fn(*mut c_void, i64, u32, *mut u64) -> Hresult,
    set_size: unsafe extern "system" fn(*mut c_void, u64) -> Hresult,
}

unsafe fn seek_file(file: &Mutex<File>, offset: i64, origin: u32, out: *mut u64) -> Hresult {
    let from = match origin {
        0 if offset >= 0 => SeekFrom::Start(offset as u64),
        1 => SeekFrom::Current(offset),
        2 => SeekFrom::End(offset),
        _ => return E_FAIL,
    };
    match file.lock().ok().and_then(|mut f| f.seek(from).ok()) {
        Some(pos) => {
            if !out.is_null() {
                *out = pos;
            }
            S_OK
        }
        None => E_FAIL,
    }
}

/// A file 7-Zip reads from.
pub struct Input(pub FileStream);

unsafe extern "system" fn input_read(this: *mut c_void, buf: *mut u8, size: u32, done: *mut u32) -> Hresult {
    let me = data::<Input, 0>(this);
    let buf: &mut [u8] = if size == 0 { &mut [] } else { std::slice::from_raw_parts_mut(buf, size as usize) };
    let Ok(mut file) = me.0 .0.lock() else { return E_FAIL };
    match file.read(buf) {
        Ok(n) => {
            if !done.is_null() {
                *done = n as u32;
            }
            S_OK
        }
        Err(_) => E_FAIL,
    }
}

unsafe extern "system" fn input_seek(this: *mut c_void, offset: i64, origin: u32, out: *mut u64) -> Hresult {
    seek_file(&data::<Input, 0>(this).0 .0, offset, origin, out)
}

impl ComClass for Input {
    fn vtables() -> [*const c_void; SLOTS] {
        const V: InStreamVtbl = InStreamVtbl { unknown: unknown::<Input, 0>(), read: input_read, seek: input_seek };
        let p = (&V as *const InStreamVtbl).cast();
        [p; SLOTS]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        (*iid == IID_IN_STREAM || *iid == IID_SEQ_IN).then_some(0)
    }
}

/// The new archive 7-Zip writes into (it seeks back to patch headers).
pub struct ArchiveOutput(pub FileStream);

unsafe extern "system" fn output_write(this: *mut c_void, buf: *const u8, size: u32, done: *mut u32) -> Hresult {
    let me = data::<ArchiveOutput, 0>(this);
    let buf: &[u8] = if size == 0 { &[] } else { std::slice::from_raw_parts(buf, size as usize) };
    let Ok(mut file) = me.0 .0.lock() else { return E_FAIL };
    if file.write_all(buf).is_err() {
        return E_FAIL;
    }
    if !done.is_null() {
        *done = size;
    }
    S_OK
}

unsafe extern "system" fn output_seek(this: *mut c_void, offset: i64, origin: u32, out: *mut u64) -> Hresult {
    seek_file(&data::<ArchiveOutput, 0>(this).0 .0, offset, origin, out)
}

unsafe extern "system" fn output_set_size(this: *mut c_void, size: u64) -> Hresult {
    let me = data::<ArchiveOutput, 0>(this);
    match me.0 .0.lock().ok().map(|f| f.set_len(size)) {
        Some(Ok(())) => S_OK,
        _ => E_FAIL,
    }
}

impl ComClass for ArchiveOutput {
    fn vtables() -> [*const c_void; SLOTS] {
        const V: OutStreamVtbl = OutStreamVtbl {
            unknown: unknown::<ArchiveOutput, 0>(),
            write: output_write,
            seek: output_seek,
            set_size: output_set_size,
        };
        let p = (&V as *const OutStreamVtbl).cast();
        [p; SLOTS]
    }
    fn slot(iid: &Guid) -> Option<usize> {
        (*iid == IID_OUT_STREAM || *iid == IID_SEQ_OUT).then_some(0)
    }
}
