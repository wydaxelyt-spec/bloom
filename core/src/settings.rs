//! Preferences and recent files, stored as plain `key=value` lines.
use crate::Overwrite;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 0 follows Windows, 1 light, 2 dark.
    pub theme: u8,
    /// `None` asks each time there is a conflict.
    pub overwrite: Option<Overwrite>,
    pub recent: Vec<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { theme: 0, overwrite: None, recent: Vec::new() }
    }
}

const MAX_RECENT: usize = 6;

impl Settings {
    pub fn location() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("Bloom").join("settings.txt"))
    }

    pub fn load(path: &Path) -> Settings {
        let mut s = Settings::default();
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            match line.split_once('=') {
                Some(("theme", v)) => s.theme = v.parse().unwrap_or(0).min(2),
                Some(("overwrite", v)) => {
                    s.overwrite = match v {
                        "keep" => Some(Overwrite::KeepBoth),
                        "replace" => Some(Overwrite::Replace),
                        "skip" => Some(Overwrite::Skip),
                        _ => None,
                    }
                }
                Some(("recent", v)) if s.recent.len() < MAX_RECENT => s.recent.push(v.into()),
                _ => {}
            }
        }
        s
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let overwrite = match self.overwrite {
            None => "ask",
            Some(Overwrite::KeepBoth) => "keep",
            Some(Overwrite::Replace) => "replace",
            Some(Overwrite::Skip) => "skip",
        };
        let mut text = format!("theme={}\noverwrite={overwrite}\n", self.theme);
        for p in &self.recent {
            text.push_str(&format!("recent={}\n", p.to_string_lossy()));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }

    pub fn remember(&mut self, file: &Path) {
        self.recent.retain(|p| p != file);
        self.recent.insert(0, file.to_path_buf());
        self.recent.truncate(MAX_RECENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let path = std::env::temp_dir().join(format!("bloom-settings-{}", std::process::id()));
        let mut s = Settings { theme: 2, overwrite: Some(Overwrite::Skip), recent: Vec::new() };
        for i in 0..9 {
            s.remember(Path::new(&format!("{i}.zip")));
        }
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
        assert_eq!(s.recent.len(), MAX_RECENT);
        std::fs::remove_file(path).unwrap();
    }
}
