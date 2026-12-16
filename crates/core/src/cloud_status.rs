//! Read Explorer's serialized Status column, including OneDrive custom states.
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPersistSerializedPropStorage, IPropertyStore, PCUSERIALIZEDPROPSTORAGE,
    PSCreateMemoryPropertyStore, PSGetImageReferenceForValue, PSGetPropertyKeyFromName,
};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows::core::{Interface, PCWSTR};

pub(crate) struct Reader(bool);

impl Reader {
    pub(crate) fn new() -> Self {
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() })
    }

    pub(crate) fn read(&self, path: &Path) -> (bool, Vec<String>) {
        if !self.0 {
            return (false, Vec::new());
        }
        unsafe { self.read_inner(path).unwrap_or_default() }
    }

    unsafe fn read_inner(&self, path: &Path) -> Option<(bool, Vec<String>)> {
        unsafe {
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let item: IShellItem2 =
                SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
            let mut shared = item
                .GetUInt32(&key("System.StorageProviderSharingStatus")?)
                .is_ok_and(|state| matches!(state, 1 | 3..=7));
            let mut icons = Vec::new();
            // OneDrive can leave the standalone sharing property empty. Explorer
            // instead obtains both sync and custom icons from this serialized store.
            let Ok(ui) = item.GetProperty(&key("System.StorageProviderUIStatus")?) else {
                return Some((shared, icons));
            };
            let ui = Value(ui);
            if let Some(store) = ui.store() {
                let state_key = key("System.StorageProviderState")?;
                if let Ok(value) = store.GetValue(&state_key) {
                    let value = Value(value);
                    if let Ok(reference) = PSGetImageReferenceForValue(&state_key, &value.0) {
                        if let Ok(text) = reference.to_string() {
                            if !text.is_empty() {
                                icons.push(text);
                            }
                        }
                        CoTaskMemFree(Some(reference.0.cast()));
                    }
                }
                let custom_key = key("System.StorageProviderCustomStates")?;
                if let Ok(value) = store.GetValue(&custom_key) {
                    let custom = Value(value);
                    if let Some(states) = custom.store() {
                        let labels = strings(&states, "System.ItemCustomState.Values");
                        shared |= labels
                            .iter()
                            .any(|label| label.eq_ignore_ascii_case("Shared"));
                        icons.extend(
                            strings(&states, "System.ItemCustomState.IconReferences")
                                .into_iter()
                                .filter(|reference| !reference.is_empty()),
                        );
                    }
                }
            }
            Some((shared, icons))
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct Value(PROPVARIANT);
impl Drop for Value {
    fn drop(&mut self) {
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}
impl Value {
    unsafe fn store(&self) -> Option<IPropertyStore> {
        unsafe {
            let value = &self.0.Anonymous.Anonymous;
            // VT_BLOB or VT_VECTOR | VT_UI1: both layouts contain count + pointer.
            let (pointer, length) = match value.vt.0 {
                65 => (value.Anonymous.blob.pBlobData, value.Anonymous.blob.cbSize),
                4113 => (value.Anonymous.caub.pElems, value.Anonymous.caub.cElems),
                _ => return None,
            };
            if pointer.is_null() || length == 0 {
                return None;
            }
            let mut raw = std::ptr::null_mut();
            PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw).ok()?;
            let store = IPropertyStore::from_raw(raw);
            let persist: IPersistSerializedPropStorage = store.cast().ok()?;
            // SetPropertyStorage copies the data; it doesn't outlive this Value.
            persist
                .SetPropertyStorage(PCUSERIALIZEDPROPSTORAGE(pointer as isize), length)
                .ok()?;
            Some(store)
        }
    }
}

unsafe fn key(name: &str) -> Option<PROPERTYKEY> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut key = PROPERTYKEY::default();
    unsafe {
        PSGetPropertyKeyFromName(PCWSTR(wide.as_ptr()), &mut key).ok()?;
    }
    Some(key)
}

unsafe fn strings(store: &IPropertyStore, name: &str) -> Vec<String> {
    unsafe {
        let Some(key) = key(name) else {
            return Vec::new();
        };
        let Ok(value) = store.GetValue(&key) else {
            return Vec::new();
        };
        let value = Value(value);
        let inner = &value.0.Anonymous.Anonymous;
        if inner.vt.0 != 4127 {
            return Vec::new();
        } // VT_VECTOR | VT_LPWSTR
        let list = inner.Anonymous.calpwstr;
        if list.pElems.is_null() || list.cElems > 128 {
            return Vec::new();
        }
        std::slice::from_raw_parts(list.pElems, list.cElems as usize)
            .iter()
            .filter_map(|text| text.to_string().ok())
            .collect()
    }
}
