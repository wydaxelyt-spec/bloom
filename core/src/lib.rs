//! Bloom's archive engine. Formats come from 7-Zip's library (`7z.dll`);
//! everything that decides what gets written to disk is in this crate.
mod archive;
mod com;
mod create;
mod error;
mod ffi;
mod library;
pub mod platform;
pub mod safety;
pub mod settings;
pub mod theme;

pub use archive::{Archive, Entry, ExtractOptions, ExtractReport, Overwrite};
pub use create::{create, CreateFormat, CreateOptions};
pub use error::{Error, Result};
pub use library::Library;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Shared between a worker thread and the UI: progress out, cancel in.
#[derive(Default)]
pub struct Control {
    pub cancel: AtomicBool,
    pub total: AtomicU64,
    pub done: AtomicU64,
    current: Mutex<String>,
}

impl Control {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    pub fn fraction(&self) -> f32 {
        let total = self.total.load(Ordering::Relaxed);
        if total == 0 {
            return 0.0;
        }
        (self.done.load(Ordering::Relaxed) as f64 / total as f64).min(1.0) as f32
    }
    pub fn current(&self) -> String {
        self.current.lock().map(|s| s.clone()).unwrap_or_default()
    }
    pub fn set_current(&self, name: &str) {
        if let Ok(mut s) = self.current.lock() {
            name.clone_into(&mut s);
        }
    }
}
