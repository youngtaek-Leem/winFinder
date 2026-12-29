#![allow(unsafe_op_in_unsafe_fn)]

use std::path::PathBuf;

pub mod file_operation;
mod preview_handler;

pub use file_operation::FileOperation;
pub use preview_handler::{PreviewNavigationCallback, ShellPreviewHost, preview_handler_available};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardFiles {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropSite {
    pub pane: usize,
    pub path: PathBuf,
}

#[derive(Debug)]
pub enum DropEvent {
    Hover(Option<DropSite>),
    Transfer {
        paths: Vec<PathBuf>,
        destination: PathBuf,
        copy: bool,
    },
    ShellCopy {
        destination: PathBuf,
        result: Result<(), String>,
    },
}

pub fn init() -> Result<(), String> {
    platform::init()
}

pub fn shutdown() {
    platform::shutdown();
}

pub fn attach_window(hwnd: isize) {
    platform::attach_window(hwnd);
}

/// Work area of the monitor containing the main window, in physical pixels.
pub fn monitor_work_area() -> Option<[i32; 4]> {
    platform::monitor_work_area()
}

#[cfg(windows)]
pub fn register_drop_target(
    find_site: impl Fn(i32, i32) -> Option<DropSite> + 'static,
    notify: impl Fn(DropEvent) + 'static,
) -> Result<(), String> {
    platform::register_drop_target(find_site, notify)
}

pub fn show_context_menu(
    paths: &[PathBuf],
    background: Option<&std::path::Path>,
    screen: (i32, i32),
) -> Result<(), String> {
    platform::show_context_menu(paths, background, screen)
}

pub fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    platform::set_clipboard_files(paths, cut)
}

pub fn paste_clipboard_files(destination: &std::path::Path) -> Result<bool, String> {
    platform::paste_clipboard_files(destination)
}

pub fn clipboard_sequence() -> u32 {
    platform::clipboard_sequence()
}

pub fn clear_clipboard_if_unchanged(sequence: u32) -> Result<bool, String> {
    platform::clear_clipboard_if_unchanged(sequence)
}

pub fn show_properties(paths: &[PathBuf]) -> Result<(), String> {
    platform::show_properties(paths)
}

pub fn open_with(path: &std::path::Path) -> Result<(), String> {
    platform::open_with(path)
}

pub fn start_drag(paths: &[PathBuf]) -> Result<(), String> {
    platform::start_drag(paths)
}

pub fn thumbnail(path: &std::path::Path, size: u32) -> Option<(Vec<u8>, u32, u32)> {
    platform::thumbnail(path, size)
}

/// Load an icon reference supplied by Explorer's property system.
pub fn status_icon(reference: &str, size: u32) -> Option<(Vec<u8>, u32, u32)> {
    #[cfg(windows)]
    { platform::status_icon(reference, size) }
    #[cfg(not(windows))]
    { let _ = (reference, size); None }
}

#[cfg(not(windows))]
mod platform {
    use std::path::{Path, PathBuf};

    pub fn init() -> Result<(), String> {
        Ok(())
    }

    pub fn shutdown() {}

    pub fn attach_window(_hwnd: isize) {}

    pub fn monitor_work_area() -> Option<[i32; 4]> {
        None
    }

    pub fn show_context_menu(
        _paths: &[PathBuf],
        _background: Option<&Path>,
        _screen: (i32, i32),
    ) -> Result<(), String> {
        Err("Windows 셸 메뉴는 Windows에서만 사용할 수 있습니다".to_string())
    }

    pub fn set_clipboard_files(_paths: &[PathBuf], _cut: bool) -> Result<(), String> {
        Err("파일 클립보드는 Windows에서만 사용할 수 있습니다".to_string())
    }

    pub fn paste_clipboard_files(_destination: &Path) -> Result<bool, String> {
        Ok(false)
    }

    pub fn clipboard_sequence() -> u32 {
        0
    }

    pub fn clear_clipboard_if_unchanged(_sequence: u32) -> Result<bool, String> {
        Ok(false)
    }

    pub fn show_properties(_paths: &[PathBuf]) -> Result<(), String> {
        Err("속성 창은 Windows에서만 사용할 수 있습니다".to_string())
    }

    pub fn open_with(_path: &Path) -> Result<(), String> {
        Err("연결 프로그램은 Windows에서만 사용할 수 있습니다".to_string())
    }

    pub fn start_drag(_paths: &[PathBuf]) -> Result<(), String> {
        Err("드래그는 Windows에서만 사용할 수 있습니다".to_string())
    }

    pub fn thumbnail(_path: &Path, _size: u32) -> Option<(Vec<u8>, u32, u32)> {
        None
    }
}

#[cfg(windows)]
mod platform;

pub fn center_on_primary_monitor() {
    #[cfg(windows)]
    platform::center_on_primary_monitor();
}
pub fn launch_file(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    { platform::launch_file(path) }
    #[cfg(not(windows))]
    { let _ = path; Err("Windows only".into()) }
}
