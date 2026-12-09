use crate::entry::SortKey;
use crate::layout::{LayoutPreset, MAX_PANES, MAX_TABS_PER_PANE};
use crate::nav::History;
use crate::view::{ColumnWidths, ViewMode};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub const STATE_VERSION: u32 = 5;
pub const DEFAULT_SIDEBAR_SPLITS: [f32; 2] = [0.3, 0.5];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub version: u32,
    #[serde(default)]
    pub window: WindowState,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub preset: LayoutPreset,
    #[serde(default = "default_split")]
    pub split_x: f32,
    #[serde(default = "default_split")]
    pub split_y: f32,
    #[serde(default)]
    pub active_pane: usize,
    #[serde(default)]
    pub panes: Vec<PaneState>,
    #[serde(default)]
    pub favorites: Vec<PathBuf>,
    #[serde(default)]
    pub search_folders: Vec<PathBuf>,
    #[serde(default = "default_sidebar_splits")]
    pub sidebar_splits: [f32; 2],
    #[serde(default)]
    pub search_tray: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Light,
    Dark,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowState {
    pub width: f32,
    pub height: f32,
    pub position: Option<[f32; 2]>,
    pub maximized: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneState {
    #[serde(default)]
    pub tabs: Vec<TabState>,
    #[serde(default)]
    pub active_tab: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TabState {
    #[serde(default)]
    pub history: History,
    #[serde(default)]
    pub sort: SortKey,
    #[serde(default)]
    pub sort_desc: bool,
    #[serde(default)]
    pub view: ViewMode,
    #[serde(default)]
    pub columns: ColumnWidths,
    #[serde(default = "default_true")]
    pub show_extensions: bool,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default)]
    pub selection: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<PathBuf>,
    #[serde(default)]
    pub scroll: f32,
}

fn default_true() -> bool {
    true
}

fn default_split() -> f32 {
    0.5
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            position: None,
            maximized: false,
        }
    }
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            history: History::new(default_dir()),
            sort: SortKey::Name,
            sort_desc: false,
            view: ViewMode::Details,
            columns: ColumnWidths::default(),
            show_extensions: true,
            show_hidden: true,
            selection: Vec::new(),
            selected: None,
            scroll: 0.0,
        }
    }
}

impl Default for PaneState {
    fn default() -> Self {
        Self {
            tabs: vec![TabState::default()],
            active_tab: 0,
        }
    }
}

impl Default for Session {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            window: WindowState::default(),
            theme: Theme::default(),
            preset: LayoutPreset::OneByTwo,
            split_x: default_split(),
            split_y: default_split(),
            active_pane: 0,
            panes: (0..MAX_PANES).map(|_| PaneState::default()).collect(),
            favorites: Vec::new(),
            search_folders: Vec::new(),
            sidebar_splits: DEFAULT_SIDEBAR_SPLITS,
            search_tray: false,
        }
    }
}

impl Session {
    pub fn normalize(&mut self) {
        let previous_version = self.version;
        self.split_x = self.split_x.clamp(0.1, 0.9);
        self.split_y = self.split_y.clamp(0.1, 0.9);
        self.favorites.dedup();
        let mut seen = std::collections::HashSet::new();
        self.search_folders
            .retain(|path| path.is_absolute() && seen.insert(path.clone()));
        let [first, second] = self.sidebar_splits;
        if !(0.0 < first && first < second && second < 1.0) {
            self.sidebar_splits = DEFAULT_SIDEBAR_SPLITS;
        }

        if self.panes.is_empty() {
            self.panes = (0..MAX_PANES).map(|_| PaneState::default()).collect();
        }
        self.panes.truncate(MAX_PANES);
        while self.panes.len() < MAX_PANES {
            self.panes.push(PaneState::default());
        }

        for pane in &mut self.panes {
            if pane.tabs.is_empty() {
                pane.tabs.push(TabState::default());
            }
            pane.tabs.truncate(MAX_TABS_PER_PANE);
            if pane.active_tab >= pane.tabs.len() {
                pane.active_tab = pane.tabs.len() - 1;
            }
            for tab in &mut pane.tabs {
                tab.history.normalize();
                tab.columns = tab.columns.normalized();
                if tab.selection.is_empty() {
                    if let Some(selected) = tab.selected.take() {
                        tab.selection.push(selected);
                    }
                } else {
                    tab.selected = None;
                }
                tab.selection.dedup();
                if tab.selection.len() > 100_000 {
                    tab.selection.truncate(100_000);
                }
            }
        }

        if self.active_pane >= self.panes.len() {
            self.active_pane = 0;
        }
        if self.window.width < 480.0 || self.window.height < 320.0 {
            self.window = WindowState::default();
        }
        if previous_version < 2 {
            for pane in &mut self.panes {
                for tab in &mut pane.tabs {
                    tab.show_hidden = true;
                }
            }
        }
        self.version = STATE_VERSION;
    }

    pub fn load() -> Option<Self> {
        let path = state_path()?;
        let bytes = std::fs::read(path).ok()?;
        let mut session: Session = serde_json::from_slice(&bytes).ok()?;
        session.normalize();
        Some(session)
    }

    pub fn save(&self) -> io::Result<()> {
        let path = state_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "config directory not available")
        })?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        save_bytes(&path, &json)
    }
}

fn default_sidebar_splits() -> [f32; 2] {
    DEFAULT_SIDEBAR_SPLITS
}

fn save_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    let (tmp, mut file) = loop {
        let suffix = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}.{suffix}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(windows)]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;
    let from: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|err| io::Error::from_raw_os_error(err.code().0 & 0xffff))
}

#[cfg(not(windows))]
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::rename(from, to)
}

pub fn state_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join("winFinder").join("state.json"))
}

pub fn default_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .or_else(|| std::env::current_dir().ok())
        .or_else(|| crate::fs::roots().into_iter().next())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_replaces_existing_file_and_preserves_it_on_failure() {
        let dir = std::env::temp_dir().join(format!("winfinder-state-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, b"old").unwrap();
        save_bytes(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(replace_file(&dir.join("missing"), &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn normalize_enforces_limits() {
        let mut session = Session {
            panes: (0..10).map(|_| PaneState::default()).collect(),
            ..Session::default()
        };
        for pane in &mut session.panes {
            pane.tabs = (0..MAX_TABS_PER_PANE + 20)
                .map(|_| TabState::default())
                .collect();
            pane.active_tab = 99;
        }
        session.normalize();
        assert_eq!(session.panes.len(), MAX_PANES);
        for pane in &session.panes {
            assert_eq!(pane.tabs.len(), MAX_TABS_PER_PANE);
            assert!(pane.active_tab < pane.tabs.len());
        }
    }

    #[test]
    fn round_trips_json() {
        let session = Session::default();
        let json = serde_json::to_vec(&session).unwrap();
        let decoded: Session = serde_json::from_slice(&json).unwrap();
        assert_eq!(decoded.panes.len(), MAX_PANES);
        assert_eq!(decoded.split_x, 0.5);
        assert_eq!(decoded.split_y, 0.5);
        assert_eq!(decoded.theme, Theme::Light);
    }

    #[test]
    fn missing_theme_defaults_to_light() {
        let json = serde_json::json!({
            "version": 2,
            "window": WindowState::default(),
            "preset": LayoutPreset::OneByTwo,
            "split_x": 0.5,
            "split_y": 0.5,
            "active_pane": 0,
            "panes": []
        });
        let decoded: Session = serde_json::from_value(json).unwrap();
        assert_eq!(decoded.theme, Theme::Light);
    }

    #[test]
    fn migration_shows_hidden_entries_and_clamps_splits() {
        let mut session = Session {
            version: 1,
            split_x: 0.0,
            split_y: 2.0,
            ..Session::default()
        };
        for pane in &mut session.panes {
            for tab in &mut pane.tabs {
                tab.show_hidden = false;
            }
        }

        session.normalize();

        assert_eq!(session.version, STATE_VERSION);
        assert_eq!(session.split_x, 0.1);
        assert_eq!(session.split_y, 0.9);
        assert!(
            session
                .panes
                .iter()
                .flat_map(|pane| &pane.tabs)
                .all(|tab| tab.show_hidden)
        );
    }
}
