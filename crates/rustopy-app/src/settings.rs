//! User settings, stored as JSON in the per-user config folder.

use rustopy_core::ConflictPolicy;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// How many transfer windows may copy at the same time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Concurrency {
    /// One job at a time; the rest wait their turn (default).
    #[default]
    One,
    Two,
    Three,
    /// Everything at once.
    All,
}

impl Concurrency {
    pub fn limit(self) -> usize {
        match self {
            Concurrency::One => 1,
            Concurrency::Two => 2,
            Concurrency::Three => 3,
            Concurrency::All => usize::MAX,
        }
    }

    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Concurrency::Two,
            2 => Concurrency::Three,
            3 => Concurrency::All,
            _ => Concurrency::One,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// Follow the Windows app mode.
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            1 => ThemeMode::Dark,
            2 => ThemeMode::Light,
            _ => ThemeMode::System,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Close a transfer window by itself once it finished without errors.
    pub auto_close: bool,
    pub notifications: bool,
    pub autostart: bool,
    /// Let the Explorer shell extension (installed by Setup) hand Explorer's
    /// copy and move operations to Rustopy.
    pub replace_explorer: bool,
    /// Take over Ctrl+V in Explorer and on the desktop (experimental).
    pub intercept_explorer: bool,
    /// "Paste with Rustopy" entries in Explorer's right-click menu.
    pub context_menu: bool,
    pub theme: ThemeMode,
    pub concurrency: Concurrency,
    pub conflict: ConflictPolicy,
    /// Automatic retries per file before it is reported as failed.
    pub retries: u32,
    pub skip_duplicates: bool,
    pub hash_duplicates: bool,
    pub verify: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto_close: true,
            notifications: true,
            autostart: false,
            replace_explorer: true,
            intercept_explorer: false,
            context_menu: false,
            theme: ThemeMode::System,
            concurrency: Concurrency::One,
            conflict: ConflictPolicy::Ask,
            retries: 3,
            skip_duplicates: true,
            hash_duplicates: false,
            verify: false,
        }
    }
}

/// `%APPDATA%\Rustopy` on Windows, `~/.config/rustopy` elsewhere.
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("Rustopy"))
            .unwrap_or_else(|| PathBuf::from("Rustopy"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rustopy")
    }
}

/// `%LOCALAPPDATA%\Rustopy\logs` on Windows.
pub fn log_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("Rustopy").join("logs"))
            .unwrap_or_else(|| PathBuf::from("logs"))
    }
    #[cfg(not(windows))]
    {
        config_dir().join("logs")
    }
}

impl Settings {
    pub fn default_path() -> PathBuf {
        config_dir().join("settings.json")
    }

    /// Loads settings; a missing or unreadable file yields the defaults.
    pub fn load_from(path: &Path) -> Settings {
        match fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "settings file is invalid, using defaults");
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    /// Writes atomically so a crash cannot leave a half-written file.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self).map_err(io::Error::other)?)?;
        fs::rename(&tmp, path)
    }

    pub fn load() -> Settings {
        Settings::load_from(&Settings::default_path())
    }

    pub fn save(&self) {
        if let Err(e) = self.save_to(&Settings::default_path()) {
            tracing::error!(error = %e, "could not save settings");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_spec() {
        let s = Settings::default();
        assert!(s.auto_close);
        assert_eq!(s.concurrency, Concurrency::One);
        assert_eq!(s.concurrency.limit(), 1);
        assert_eq!(s.conflict, ConflictPolicy::Ask);
        assert_eq!(s.retries, 3);
        assert!(s.replace_explorer);
        assert!(!s.intercept_explorer && !s.context_menu, "the experimental hooks are opt-in");
    }

    #[test]
    fn roundtrips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("settings.json");
        let mut s = Settings::default();
        s.auto_close = false;
        s.concurrency = Concurrency::All;
        s.theme = ThemeMode::Light;
        s.conflict = ConflictPolicy::KeepBoth;
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), s);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        fs::write(&path, r#"{ "auto_close": false }"#).unwrap();
        let s = Settings::load_from(&path);
        assert!(!s.auto_close);
        assert_eq!(s.retries, 3);
        assert!(s.notifications);
    }

    #[test]
    fn corrupt_file_yields_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        assert_eq!(Settings::load_from(&dir.path().join("absent.json")), Settings::default());
    }

    #[test]
    fn index_helpers_roundtrip() {
        for c in [Concurrency::One, Concurrency::Two, Concurrency::Three, Concurrency::All] {
            assert_eq!(Concurrency::from_index(c.index()), c);
        }
        for t in [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light] {
            assert_eq!(ThemeMode::from_index(t.index()), t);
        }
    }
}
