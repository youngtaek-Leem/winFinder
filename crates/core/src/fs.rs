use crate::entry::Entry;
#[cfg(windows)]
use crate::entry::OneDriveStatus;
use std::io;
use std::path::{Path, PathBuf};

#[cfg(not(windows))]
pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
    list_dir_impl(path, false)
}

pub fn list_search_dir(path: &Path) -> io::Result<Vec<Entry>> {
    list_dir_impl(path, true)
}

#[cfg(not(windows))]
fn list_dir_impl(path: &Path, skip_links: bool) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in std::fs::read_dir(path)? {
        let item = item?;
        if skip_links && item.file_type()?.is_symlink() {
            continue;
        }
        let metadata = match item.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        let name = item.file_name().to_string_lossy().into_owned();
        let item_path = item.path();
        let extension = item_path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_lowercase();
        entries.push(Entry {
            name: name.clone(),
            path: item_path,
            is_dir: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: metadata.modified().ok(),
            created: metadata.created().ok(),
            accessed: metadata.accessed().ok(),
            attributes: 0,
            hidden: name.starts_with('.'),
            extension,
            one_drive: None,
            one_drive_shared: false,
            one_drive_icons: Vec::new(),
        });
    }
    Ok(entries)
}

#[cfg(windows)]
pub fn list_dir(path: &Path) -> io::Result<Vec<Entry>> {
    list_dir_impl(path, false)
}

#[cfg(windows)]
fn list_dir_impl(path: &Path, skip_links: bool) -> io::Result<Vec<Entry>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
        FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
    };
    use windows::core::PCWSTR;

    let search = io_path(&path.join("*"));
    let wide: Vec<u16> = search
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut data = WIN32_FIND_DATAW::default();
    let handle = match unsafe {
        FindFirstFileExW(
            PCWSTR(wide.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(handle) => handle,
        Err(err) => {
            let code = err.code().0 & 0xFFFF;
            if code == 2 && path.is_dir() {
                return Ok(Vec::new());
            }
            return Err(io::Error::from_raw_os_error(code));
        }
    };

    let mut entries = Vec::new();
    let one_drive_roots: Vec<PathBuf> = ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    loop {
        let name_len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = String::from_utf16_lossy(&data.cFileName[..name_len]);
        let is_link = data.dwFileAttributes & 0x400 != 0 && data.dwReserved0 & 0x2000_0000 != 0;
        if !name.is_empty() && name != "." && name != ".." && !(skip_links && is_link) {
            let attrs = data.dwFileAttributes;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
            let hidden = (attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0)) != 0;
            let item_path = path.join(std::ffi::OsString::from_wide(&data.cFileName[..name_len]));
            let one_drive = if is_in_one_drive(&item_path, &one_drive_roots) {
                Some(one_drive_status(attrs, data.dwReserved0))
            } else {
                None
            };
            let extension = item_path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or_default()
                .to_lowercase();
            entries.push(Entry {
                name,
                path: item_path.clone(),
                is_dir,
                size: if is_dir {
                    0
                } else {
                    ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64
                },
                modified: filetime_to_systemtime(&data.ftLastWriteTime),
                created: filetime_to_systemtime(&data.ftCreationTime),
                accessed: filetime_to_systemtime(&data.ftLastAccessTime),
                attributes: attrs,
                hidden,
                extension,
                one_drive,
                one_drive_shared: false,
                one_drive_icons: Vec::new(),
            });
        }

        match unsafe { FindNextFileW(handle, &mut data) } {
            Ok(()) => continue,
            Err(err) => {
                let code = err.code().0 & 0xFFFF;
                if code != 18 {
                    unsafe {
                        let _ = FindClose(handle);
                    }
                    return Err(io::Error::from_raw_os_error(code));
                }
            }
        }
        break;
    }

    unsafe {
        let _ = FindClose(handle);
    }

    Ok(entries)
}

pub fn io_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        if path.as_os_str().len() >= 240 && path.is_absolute() {
            let wide: Vec<_> = path.as_os_str().encode_wide().collect();
            if wide.starts_with(&[92, 92, 63, 92]) {
                return path.to_owned();
            }
            let (prefix, tail) = if wide.starts_with(&[92, 92]) {
                (r"\\?\UNC\", &wide[2..])
            } else {
                (r"\\?\", &wide[..])
            };
            let extended: Vec<_> = prefix.encode_utf16().chain(tail.iter().copied()).collect();
            return PathBuf::from(std::ffi::OsString::from_wide(&extended));
        }
    }
    path.to_owned()
}

#[cfg(windows)]
fn is_in_one_drive(path: &Path, roots: &[PathBuf]) -> bool {
    let path = path.to_string_lossy().replace('/', "\\").to_lowercase();
    roots.iter().any(|root| {
        let root = root.to_string_lossy().replace('/', "\\").to_lowercase();
        let root = root.trim_end_matches('\\');
        path == root
            || path
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('\\'))
    })
}

#[cfg(windows)]
fn one_drive_status(attributes: u32, reparse_tag: u32) -> OneDriveStatus {
    use windows::Win32::Storage::CloudFilters::CfGetPlaceholderStateFromAttributeTag;
    let placeholder = unsafe { CfGetPlaceholderStateFromAttributeTag(attributes, reparse_tag) };
    one_drive_status_from_state(attributes, placeholder)
}

#[cfg(windows)]
fn one_drive_status_from_state(
    attributes: u32,
    placeholder: windows::Win32::Storage::CloudFilters::CF_PLACEHOLDER_STATE,
) -> OneDriveStatus {
    use windows::Win32::Storage::CloudFilters::{
        CF_PLACEHOLDER_STATE_IN_SYNC, CF_PLACEHOLDER_STATE_INVALID, CF_PLACEHOLDER_STATE_PARTIAL,
        CF_PLACEHOLDER_STATE_PARTIALLY_ON_DISK, CF_PLACEHOLDER_STATE_PLACEHOLDER,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_UNPINNED,
    };

    let is_placeholder = placeholder != CF_PLACEHOLDER_STATE_INVALID
        && placeholder.0 & CF_PLACEHOLDER_STATE_PLACEHOLDER.0 != 0;
    let needs_recall = attributes
        & (FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
            | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
            | FILE_ATTRIBUTE_OFFLINE.0)
        != 0;
    if attributes & FILE_ATTRIBUTE_PINNED.0 != 0 {
        let partial = is_placeholder
            && placeholder.0
                & (CF_PLACEHOLDER_STATE_PARTIAL.0 | CF_PLACEHOLDER_STATE_PARTIALLY_ON_DISK.0)
                != 0;
        return if needs_recall || partial {
            OneDriveStatus::NotInSync
        } else {
            OneDriveStatus::AlwaysAvailable
        };
    }
    if is_placeholder && placeholder.0 & CF_PLACEHOLDER_STATE_IN_SYNC.0 == 0 {
        return OneDriveStatus::NotInSync;
    }
    if needs_recall || attributes & FILE_ATTRIBUTE_UNPINNED.0 != 0 {
        return OneDriveStatus::OnlineOnly;
    }
    OneDriveStatus::LocallyAvailable
}

#[cfg(windows)]
fn filetime_to_systemtime(
    ft: &windows::Win32::Foundation::FILETIME,
) -> Option<std::time::SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    if ticks == 0 {
        return None;
    }
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let secs = ticks / 10_000_000;
    if secs < EPOCH_DIFF_SECS {
        return None;
    }
    std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs - EPOCH_DIFF_SECS))
}

#[cfg(windows)]
pub fn roots() -> Vec<PathBuf> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    let mut result = Vec::new();
    for i in 0..26 {
        if mask & (1 << i) != 0 {
            result.push(PathBuf::from(format!("{}:\\", (b'A' + i as u8) as char)));
        }
    }
    result
}

#[cfg(not(windows))]
pub fn roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

pub fn quick_access() -> Vec<(String, PathBuf)> {
    let mut items = Vec::new();
    if let Some(dirs) = directories::UserDirs::new() {
        items.push(("홈".to_string(), dirs.home_dir().to_path_buf()));
        if let Some(path) = dirs.desktop_dir() {
            items.push(("데스크톱".to_string(), path.to_path_buf()));
        }
        if let Some(path) = dirs.download_dir() {
            items.push(("다운로드".to_string(), path.to_path_buf()));
        }
        if let Some(path) = dirs.document_dir() {
            items.push(("문서".to_string(), path.to_path_buf()));
        }
    }
    items
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn one_drive_paths_respect_case_and_folder_boundaries() {
        let roots = vec![PathBuf::from(r"C:\Users\Me\OneDrive - Work")];
        assert!(is_in_one_drive(
            Path::new(r"c:\users\me\onedrive - work\report.txt"),
            &roots
        ));
        assert!(!is_in_one_drive(
            Path::new(r"C:\Users\Me\OneDrive - Workplace\report.txt"),
            &roots
        ));
    }

    #[cfg(windows)]
    #[test]
    fn one_drive_attributes_map_to_availability() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED};
        assert_eq!(
            one_drive_status(FILE_ATTRIBUTE_PINNED.0, 0),
            OneDriveStatus::AlwaysAvailable
        );
        assert_eq!(
            one_drive_status(FILE_ATTRIBUTE_UNPINNED.0, 0),
            OneDriveStatus::OnlineOnly
        );
    }

    #[cfg(windows)]
    #[test]
    fn pinned_file_is_ready_only_when_local_data_is_available_and_validated() {
        use windows::Win32::Storage::CloudFilters::{
            CF_PLACEHOLDER_STATE, CF_PLACEHOLDER_STATE_IN_SYNC, CF_PLACEHOLDER_STATE_INVALID,
            CF_PLACEHOLDER_STATE_PARTIAL, CF_PLACEHOLDER_STATE_PARTIALLY_ON_DISK,
            CF_PLACEHOLDER_STATE_PLACEHOLDER,
        };
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_UNPINNED,
        };

        let pinned = FILE_ATTRIBUTE_PINNED.0;
        let placeholder = CF_PLACEHOLDER_STATE_PLACEHOLDER;
        let synced = CF_PLACEHOLDER_STATE(placeholder.0 | CF_PLACEHOLDER_STATE_IN_SYNC.0);
        let validating = CF_PLACEHOLDER_STATE(synced.0 | CF_PLACEHOLDER_STATE_PARTIAL.0);
        let partial = CF_PLACEHOLDER_STATE(validating.0 | CF_PLACEHOLDER_STATE_PARTIALLY_ON_DISK.0);
        for (attrs, state, expected) in [
            (
                pinned | FILE_ATTRIBUTE_RECALL_ON_OPEN.0,
                synced,
                OneDriveStatus::NotInSync,
            ),
            (
                pinned | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0,
                synced,
                OneDriveStatus::NotInSync,
            ),
            (
                pinned | FILE_ATTRIBUTE_OFFLINE.0,
                CF_PLACEHOLDER_STATE_INVALID,
                OneDriveStatus::NotInSync,
            ),
            (pinned, partial, OneDriveStatus::NotInSync),
            (pinned, validating, OneDriveStatus::NotInSync),
            (pinned, synced, OneDriveStatus::AlwaysAvailable),
            (pinned, placeholder, OneDriveStatus::AlwaysAvailable),
            (
                pinned,
                CF_PLACEHOLDER_STATE_INVALID,
                OneDriveStatus::AlwaysAvailable,
            ),
            (
                FILE_ATTRIBUTE_UNPINNED.0,
                synced,
                OneDriveStatus::OnlineOnly,
            ),
            (0, synced, OneDriveStatus::LocallyAvailable),
            (0, placeholder, OneDriveStatus::NotInSync),
        ] {
            assert_eq!(
                one_drive_status_from_state(attrs, state),
                expected,
                "{attrs:#x}, {state:?}"
            );
        }
    }

    #[test]
    fn nonexistent_directory_is_an_error() {
        let path = std::env::temp_dir().join(format!("winfinder-missing-{}", std::process::id()));
        assert!(!path.exists());
        assert_eq!(list_dir(&path).unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn empty_directory_is_not_an_error() {
        let path = std::env::temp_dir().join(format!("winfinder-empty-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        assert!(list_dir(&path).unwrap().is_empty());
        std::fs::remove_dir(path).unwrap();
    }

    #[test]
    fn lists_current_directory() {
        let entries = list_dir(Path::new(".")).unwrap();
        assert!(!entries.is_empty());
    }
}


/// Populate Explorer status separately from fast directory enumeration.
/// Cancellation is checked between shell calls; an in-flight COM call may finish.
pub fn enrich_one_drive_status(entries: &mut [Entry], cancelled: impl Fn() -> bool) {
    #[cfg(windows)]
    {
        let reader = crate::cloud_status::Reader::new();
        for entry in entries {
            if cancelled() { break; }
            if entry.one_drive.is_some() {
                let (shared, icons) = reader.read(&entry.path);
                if cancelled() { break; }
                entry.one_drive_shared = shared;
                entry.one_drive_icons = icons;
            }
        }
    }
    #[cfg(not(windows))]
    { let _ = (entries, cancelled); }
}
