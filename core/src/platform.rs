//! The few things Bloom asks Windows. Other systems get neutral answers.
use std::path::Path;

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        pub fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut c_void, len: *mut u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        pub fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, flags: u32) -> i32;
    }
    pub fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().chain([0]).collect()
    }
    pub fn user_dword(key: &str, value: &str) -> Option<u32> {
        const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
        const RRF_RT_REG_DWORD: u32 = 0x10;
        let (key, value) = (wide(key.as_ref()), wide(value.as_ref()));
        let mut out = 0u32;
        let mut len = 4u32;
        // SAFETY: strings are terminated and `out` is `len` bytes.
        let rc = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut out as *mut u32).cast(), &mut len)
        };
        (rc == 0).then_some(out)
    }
}

/// Free bytes on the drive holding `path` (or its nearest existing parent).
pub fn free_space(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        let existing = path.ancestors().find(|p| p.is_dir())?;
        let dir = win::wide(existing.as_os_str());
        let mut free = 0;
        // SAFETY: `dir` is terminated; unused outputs may be null.
        let ok = unsafe { win::GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
        (ok != 0).then_some(free)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// The user's Windows accent colour as (r, g, b).
pub fn accent_color() -> Option<(u8, u8, u8)> {
    #[cfg(windows)]
    {
        let abgr = win::user_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")?;
        Some((abgr as u8, (abgr >> 8) as u8, (abgr >> 16) as u8))
    }
    #[cfg(not(windows))]
    None
}

pub fn prefers_dark() -> bool {
    #[cfg(windows)]
    {
        win::user_dword("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", "AppsUseLightTheme") == Some(0)
    }
    #[cfg(not(windows))]
    false
}

/// False when the user has turned animations off in Windows.
pub fn animations_enabled() -> bool {
    #[cfg(windows)]
    {
        const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
        let mut on = 1i32;
        // SAFETY: this action writes one BOOL.
        unsafe { win::SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
        on != 0
    }
    #[cfg(not(windows))]
    true
}
