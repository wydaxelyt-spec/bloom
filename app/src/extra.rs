//! LZ4 and Brotli, which 7-Zip doesn't read.
use bloom_core::{platform, Control, Error, Result};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// A decompressed copy in a private folder, removed on drop.
pub struct Unpacked {
    dir: PathBuf,
    pub file: PathBuf,
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn handles(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| ["lz4", "br", "tlz4"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// Reports how much of the compressed file has been read.
struct Counted<'a, R> {
    inner: R,
    read: u64,
    control: &'a Control,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        self.control.done.store(self.read, Ordering::Relaxed);
        Ok(n)
    }
}

/// Copies the "downloaded from the internet" marker, where there is one.
pub fn copy_zone(from: &Path, to: &Path) {
    if cfg!(windows) {
        let stream = |p: &Path| {
            let mut s = p.as_os_str().to_owned();
            s.push(":Zone.Identifier");
            PathBuf::from(s)
        };
        if let Ok(zone) = fs::read(stream(from)) {
            let _ = fs::write(stream(to), zone);
        }
    }
}

pub fn unpack(path: &Path, control: &Control) -> Result<Unpacked> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("bloom-x-{}-{stamp}", std::process::id()));
    fs::create_dir(&dir)?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let tlz4 = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("tlz4"));
    let name = if tlz4 { format!("{stem}.tar") } else { stem };
    let name = bloom_core::safety::sanitize(&name).unwrap_or_else(|| "file".into());
    let unpacked = Unpacked { file: dir.join(name), dir };

    let total = fs::metadata(path)?.len();
    control.total.store(total, Ordering::Relaxed);
    control.set_current(&path.file_name().unwrap_or_default().to_string_lossy());
    // Leave some room on the drive even if the file expands without end.
    let limit = platform::free_space(&unpacked.dir).map_or(u64::MAX, |f| f.saturating_sub(256 << 20));

    let mut source = Counted { inner: File::open(path)?, read: 0, control };
    let mut out = File::create(&unpacked.file)?;
    let brotli = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("br"));
    let mut buf = vec![0u8; 1 << 16];
    let mut written = 0u64;
    let mut pump = |reader: &mut dyn Read| -> Result<()> {
        loop {
            if control.cancelled() {
                return Err(Error::Cancelled);
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            written += n as u64;
            if written > limit {
                return Err(Error::Engine("Not enough disk space to unpack this file.".into()));
            }
            out.write_all(&buf[..n])?;
        }
    };
    if brotli {
        let mut decoder = brotli::Decompressor::new(&mut source, 1 << 16);
        pump(&mut decoder)?;
    } else {
        let mut decoder = lz4_flex::frame::FrameDecoder::new(&mut source);
        pump(&mut decoder)?;
    }
    control.done.store(total, Ordering::Relaxed);
    drop(out);
    copy_zone(path, &unpacked.file);
    Ok(unpacked)
}
