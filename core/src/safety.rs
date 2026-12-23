//! Rules for what an archive is allowed to do to the disk.
use std::fs;
use std::path::{Path, PathBuf};

/// Turns a name stored in an archive into a relative path that stays inside
/// the destination. Returns `None` if the name can't be made safe.
pub fn sanitize(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        // A leading drive letter ("C:") is dropped; other colons would reach
        // NTFS alternate data streams.
        let is_drive = out.as_os_str().is_empty()
            && part.len() == 2
            && part.ends_with(':')
            && part.as_bytes()[0].is_ascii_alphabetic();
        if is_drive {
            continue;
        }
        out.push(clean_component(part));
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn clean_component(part: &str) -> String {
    let mut s: String = part
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows silently strips trailing dots and spaces, so "a. " would alias "a".
    let trimmed = s.trim_end_matches(['.', ' ']).len();
    s.truncate(trimmed);
    if s.is_empty() {
        return "_".into();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p)
            .is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    };
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") {
        s.insert(0, '_');
    }
    s
}

/// True if any existing folder between `root` and `root/relative` is a link or
/// junction, which could redirect a write outside `root`.
pub fn crosses_link(root: &Path, relative: &Path) -> bool {
    let mut at = root.to_path_buf();
    for part in relative.components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// "report.pdf" becomes "report (2).pdf" until the name is free.
pub fn unique_path(path: &Path) -> PathBuf {
    if fs::symlink_metadata(path).is_err() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("unbounded range")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Warning {
    NotEnoughSpace { needed: u64, free: u64 },
    SuspiciousRatio { packed: u64, unpacked: u64 },
}

const GIB: u64 = 1 << 30;

/// Checks to run before extracting.
pub fn assess(unpacked: u64, packed: u64, free: Option<u64>) -> Vec<Warning> {
    let mut warnings = Vec::new();
    if let Some(free) = free.filter(|&f| unpacked > f) {
        warnings.push(Warning::NotEnoughSpace { needed: unpacked, free });
    }
    if unpacked > GIB && unpacked / packed.max(1) > 100 {
        warnings.push(Warning::SuspiciousRatio { packed, unpacked });
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_is_rejected() {
        for bad in ["../x", "a/../../x", "a\\..\\x", "..", "", "/", "./."] {
            assert_eq!(sanitize(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn roots_are_stripped() {
        assert_eq!(sanitize("/etc/passwd"), Some(PathBuf::from("etc/passwd")));
        assert_eq!(sanitize("C:\\Windows\\a.dll"), Some(PathBuf::from("Windows/a.dll")));
        assert_eq!(sanitize("\\\\server\\share\\f"), Some(PathBuf::from("server/share/f")));
    }

    #[test]
    fn windows_traps_are_defused() {
        assert_eq!(sanitize("file.txt:stream"), Some(PathBuf::from("file.txt_stream")));
        assert_eq!(sanitize("CON"), Some(PathBuf::from("_CON")));
        assert_eq!(sanitize("lpt1.log"), Some(PathBuf::from("_lpt1.log")));
        assert_eq!(sanitize("a. "), Some(PathBuf::from("a")));
        assert_eq!(sanitize("console.txt"), Some(PathBuf::from("console.txt")));
    }

    #[test]
    fn warnings() {
        assert!(assess(10, 1, Some(100)).is_empty());
        assert_eq!(assess(200, 100, Some(100)).len(), 1);
        assert_eq!(assess(10 * GIB, 1024, None).len(), 1);
    }
}
