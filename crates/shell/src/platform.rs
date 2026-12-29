use crate::{DropEvent, DropSite};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{
    GlobalFree, HWND, LPARAM, LRESULT, POINT, POINTL, WPARAM,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize, DVASPECT_CONTENT,
    FORMATETC, IBindCtx, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource,
    IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
    RegisterDragDrop, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::{
    BHID_SFObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    CFSTR_FILEDESCRIPTORA, CFSTR_FILEDESCRIPTORW, CFSTR_SHELLIDLIST, DefSubclassProc,
    IContextMenu, IContextMenu2, IContextMenu3, IDataObjectAsyncCapability,
    ILFindLastID, ILFree, IShellFolder, IShellItem, IShellItemArray, OAIF_ALLOW_REGISTRATION,
    OAIF_EXEC, OPENASINFO,
    RemoveWindowSubclass, SHBindToParent, SHCreateDataObject, SHCreateItemFromParsingName,
    SHCreateShellItemArrayFromDataObject, SHDoDragDrop, SHMultiFileProperties, SHOP_FILEPATH,
    SHObjectProperties, SHOpenWithDialog, SHParseDisplayName, SIGDN_FILESYSPATH, SetWindowSubclass,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW, SW_SHOWNORMAL, SetForegroundWindow,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TrackPopupMenuEx, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_LBUTTONUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
};
use windows::core::{BOOL as CoreBOOL, Interface, PCSTR, PCWSTR, PWSTR, Ref, implement};

static WINDOW: AtomicIsize = AtomicIsize::new(0);
static OLE_INITIALIZED: AtomicBool = AtomicBool::new(false);
static DROP_TARGET_REGISTERED: AtomicBool = AtomicBool::new(false);
const FILE_DROP_EFFECTS: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0);

const SUBCLASS_ID: usize = 0x7766_6e64;
const ID_CMD_FIRST: u32 = 1;
const ID_CMD_LAST: u32 = 0x7fff;
const CFSTR_PERFORMEDDROPEFFECT: windows::core::PCWSTR = windows::core::w!("Performed DropEffect");

pub fn init() -> Result<(), String> {
    unsafe {
        OleInitialize(None).map_err(|err| format!("OLE 초기화 실패: {err}"))?;
        OLE_INITIALIZED.store(true, Ordering::Release);
    }
    Ok(())
}

pub fn shutdown() {
    if DROP_TARGET_REGISTERED.swap(false, Ordering::AcqRel)
        && let Some(hwnd) = window_handle()
    {
        unsafe {
            let _ = RevokeDragDrop(hwnd);
        }
    }
    if OLE_INITIALIZED.swap(false, Ordering::AcqRel) {
        unsafe {
            OleUninitialize();
        }
    }
}

pub fn attach_window(hwnd: isize) {
    WINDOW.store(hwnd, Ordering::Release);
}

pub(crate) fn window_handle() -> Option<HWND> {
    let raw = WINDOW.load(Ordering::Acquire);
    (raw != 0).then_some(HWND(raw as *mut core::ffi::c_void))
}

pub fn monitor_work_area() -> Option<[i32; 4]> {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    let monitor = unsafe { MonitorFromWindow(window_handle()?, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let rect = info.rcWork;
    Some([rect.left, rect.top, rect.right, rect.bottom])
}

fn hwnd() -> Result<HWND, String> {
    window_handle().ok_or_else(|| "창 핸들을 찾을 수 없습니다".to_string())
}

pub fn register_drop_target(
    find_site: impl Fn(i32, i32) -> Option<DropSite> + 'static,
    notify: impl Fn(DropEvent) + 'static,
) -> Result<(), String> {
    if DROP_TARGET_REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let hwnd = hwnd()?;
    let target: IDropTarget = DropTarget {
        find_site: Box::new(find_site),
        notify: Box::new(notify),
        session: RefCell::new(None),
    }
    .into();
    unsafe {
        RegisterDragDrop(hwnd, &target).map_err(|err| format!("드롭 대상 등록 실패: {err}"))?;
    }
    DROP_TARGET_REGISTERED.store(true, Ordering::Release);
    Ok(())
}

pub fn show_context_menu(
    paths: &[PathBuf],
    background: Option<&Path>,
    screen: (i32, i32),
) -> Result<(), String> {
    let hwnd = hwnd()?;
    unsafe {
        let menu = build_context_menu(paths, background, hwnd)?;
        let hmenu = CreatePopupMenu().map_err(|err| format!("메뉴 생성 실패: {err}"))?;
        let hr = menu.QueryContextMenu(
            hmenu,
            0,
            ID_CMD_FIRST,
            ID_CMD_LAST,
            CMF_NORMAL | CMF_EXTENDEDVERBS,
        );
        if hr.is_err() {
            let _ = DestroyMenu(hmenu);
            return Err(format!("셸 메뉴 구성 실패: {hr:?}"));
        }

        let context = Box::new(MenuContext {
            menu,
            menu2: None,
            menu3: None,
        });
        let mut context = context;
        context.menu2 = context.menu.cast::<IContextMenu2>().ok();
        context.menu3 = context.menu.cast::<IContextMenu3>().ok();
        let context_ptr = Box::into_raw(context);
        let _ = SetWindowSubclass(
            hwnd,
            Some(menu_subclass_proc),
            SUBCLASS_ID,
            context_ptr as usize,
        );
        let _ = SetForegroundWindow(hwnd);
        let (x, y) = if screen == (0, 0) {
            let mut point = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut point);
            (point.x, point.y)
        } else {
            screen
        };
        let command = TrackPopupMenuEx(
            hmenu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN).0,
            x,
            y,
            hwnd,
            None,
        )
        .0 as u32;
        let _ = RemoveWindowSubclass(hwnd, Some(menu_subclass_proc), SUBCLASS_ID);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));

        // The shell's New handler reads the selected submenu item during invocation.
        let result = if command != 0 {
            invoke_context_command(&(*context_ptr).menu, hwnd, command)
        } else {
            Ok(())
        };
        let _ = DestroyMenu(hmenu);
        drop(Box::from_raw(context_ptr));
        result?;
    }
    let _ = hwnd;
    Ok(())
}

unsafe fn build_context_menu(
    paths: &[PathBuf],
    background: Option<&Path>,
    hwnd: HWND,
) -> Result<IContextMenu, String> {
    unsafe {
        if let Some(folder) = background {
            let item: IShellItem =
                SHCreateItemFromParsingName(PCWSTR(wide_path(folder).as_ptr()), None::<&IBindCtx>)
                    .map_err(|err| format!("배경 셸 항목 생성 실패: {err}"))?;
            let folder: IShellFolder = item
                .BindToHandler(None::<&IBindCtx>, &BHID_SFObject)
                .map_err(|err| format!("배경 폴더 바인딩 실패: {err}"))?;
            return folder
                .CreateViewObject(hwnd)
                .map_err(|err| format!("배경 메뉴 생성 실패: {err}"));
        }

        let first = paths
            .first()
            .ok_or_else(|| "메뉴를 표시할 항목이 없습니다".to_string())?;
        let mut absolute_pidls = Vec::with_capacity(paths.len());
        for path in paths {
            let mut pidl = std::ptr::null_mut();
            SHParseDisplayName(
                PCWSTR(wide_path(path).as_ptr()),
                None::<&IBindCtx>,
                &mut pidl,
                0,
                None,
            )
            .map_err(|err| format!("PIDL 생성 실패 {}: {err}", path.display()))?;
            absolute_pidls.push(pidl);
        }

        let mut child = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(absolute_pidls[0] as *const _, Some(&mut child))
            .map_err(|err| format!("부모 폴더 바인딩 실패: {err}"))?;
        let children: Vec<*const _> = absolute_pidls
            .iter()
            .map(|pidl| ILFindLastID(*pidl) as *const _)
            .collect();
        let result = parent
            .GetUIObjectOf(hwnd, &children, None)
            .map_err(|err| format!("셸 메뉴 객체 생성 실패: {err}"));

        for pidl in absolute_pidls {
            ILFree(Some(pidl as *const _));
        }
        let _ = first;
        result
    }
}

unsafe fn invoke_context_command(
    menu: &IContextMenu,
    hwnd: HWND,
    command: u32,
) -> Result<(), String> {
    let offset = command.saturating_sub(ID_CMD_FIRST);
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: 0,
        hwnd,
        lpVerb: PCSTR(offset as usize as *const u8),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        menu.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO)
            .map_err(|err| format!("셸 메뉴 명령 실행 실패: {err}"))
    }
}

struct MenuContext {
    menu: IContextMenu,
    menu2: Option<IContextMenu2>,
    menu3: Option<IContextMenu3>,
}

unsafe extern "system" fn menu_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    refdata: usize,
) -> LRESULT {
    if refdata != 0
        && matches!(
            msg,
            WM_DRAWITEM | WM_MEASUREITEM | WM_INITMENUPOPUP | WM_MENUCHAR
        )
    {
        let context = &*(refdata as *const MenuContext);
        let mut result = LRESULT(0);
        if let Some(menu3) = &context.menu3 {
            let _ = unsafe { menu3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)) };
            return result;
        }
        if let Some(menu2) = &context.menu2 {
            let _ = unsafe { menu2.HandleMenuMsg(msg, wparam, lparam) };
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let owner = hwnd()?;
    let menu = unsafe { build_context_menu(paths, None, owner) }?;
    let verb = if cut { windows::core::s!("cut") } else { windows::core::s!("copy") };
    invoke_clipboard_verb(&menu, owner, verb)
}

fn invoke_clipboard_verb(menu: &IContextMenu, owner: HWND, verb: PCSTR) -> Result<(), String> {
    let command = CMINVOKECOMMANDINFO {
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
        hwnd: owner,
        lpVerb: verb,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { menu.InvokeCommand(&command) }
        .map_err(|error| format!("Windows 파일 클립보드 명령 실패: {error}"))
}

fn with_open_clipboard<T>(
    owner: Option<HWND>,
    operation: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    unsafe { OpenClipboard(owner) }.map_err(|err| format!("클립보드 열기 실패: {err}"))?;
    let result = operation();
    let _ = unsafe { CloseClipboard() };
    result
}

pub fn clipboard_sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn clear_clipboard_if_unchanged(sequence: u32) -> Result<bool, String> {
    if sequence == 0 {
        return Ok(false);
    }
    with_open_clipboard(Some(hwnd()?), || unsafe {
        if GetClipboardSequenceNumber() == sequence {
            EmptyClipboard()
                .map(|_| true)
                .map_err(|err| format!("클립보드 지우기 실패: {err}"))
        } else {
            Ok(false)
        }
    })
}

pub fn paste_clipboard_files(destination: &Path) -> Result<bool, String> {
    // RDP can expose descriptors and streams without local paths. The folder's
    // Paste command lets the shell retrieve them from the clipboard provider.
    let available = unsafe {
        IsClipboardFormatAvailable(u32::from(CF_HDROP.0)).is_ok()
            || [CFSTR_FILEDESCRIPTORW, CFSTR_FILEDESCRIPTORA, CFSTR_SHELLIDLIST]
                .into_iter()
                .map(|name| RegisterClipboardFormatW(name))
                .any(|format| format != 0 && IsClipboardFormatAvailable(format).is_ok())
    };
    if !available {
        return Ok(false);
    }
    let owner = hwnd()?;
    let menu = unsafe { build_context_menu(&[], Some(destination), owner) }?;
    invoke_clipboard_verb(&menu, owner, windows::core::s!("paste"))?;
    Ok(true)
}

pub fn show_properties(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("속성을 표시할 항목이 없습니다".to_string());
    }
    let hwnd = hwnd()?;
    if paths.len() == 1 {
        let path = wide_path(&paths[0]);
        let ok = unsafe {
            SHObjectProperties(
                Some(hwnd),
                SHOP_FILEPATH,
                PCWSTR(path.as_ptr()),
                PCWSTR::null(),
            )
        };
        if ok.as_bool() {
            Ok(())
        } else {
            Err("속성 창을 열 수 없습니다".to_string())
        }
    } else {
        let data = create_data_object(paths)?;
        unsafe { SHMultiFileProperties(&data, 0) }
            .map_err(|err| format!("속성 창을 열 수 없습니다: {err}"))
    }
}

pub fn open_with(path: &Path) -> Result<(), String> {
    let hwnd = hwnd()?;
    let file = wide_path(path);
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    unsafe { SHOpenWithDialog(Some(hwnd), &info) }
        .map_err(|err| format!("연결 프로그램 창을 열 수 없습니다: {err}"))
}

pub fn thumbnail(path: &Path, size: u32) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return None;
        }
        let result = thumbnail_impl(path, size);
        CoUninitialize();
        result
    }
}

fn thumbnail_impl(path: &Path, size: u32) -> Option<(Vec<u8>, u32, u32)> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, HDC, HGDIOBJ, ReleaseDC,
    };
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
    };

    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide_path(path).as_ptr()), None::<&IBindCtx>)
                .ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE {
                    cx: size as i32,
                    cy: size as i32,
                },
                SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let mut bitmap = BITMAP::default();
        let loaded = GetObjectW(
            HGDIOBJ(hbitmap.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bitmap as *mut _ as *mut core::ffi::c_void),
        );
        if loaded == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
            return None;
        }
        let width = bitmap.bmWidth as u32;
        let height = bitmap.bmHeight as u32;
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let dc: HDC = GetDC(None);
        if dc.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbitmap.0));
            return None;
        }
        let lines = GetDIBits(
            dc,
            hbitmap,
            0,
            height,
            Some(pixels.as_mut_ptr() as *mut core::ffi::c_void),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        if lines == 0 {
            return None;
        }
        let mut has_alpha = false;
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            has_alpha |= pixel[3] != 0;
        }
        if !has_alpha {
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        Some((pixels, width, height))
    }
}

pub fn start_drag(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let hwnd = hwnd()?;
    let data = create_data_object(paths)?;
    let source: IDropSource = DropSource.into();
    let result = unsafe { SHDoDragDrop(Some(hwnd), &data, &source, FILE_DROP_EFFECTS) };
    // OLE captures the mouse and can consume the release that winit expects.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0)) };
    result
        .map(|_| ())
        .map_err(|err| format!("드래그 시작 실패: {err}"))
}

fn create_data_object(paths: &[PathBuf]) -> Result<IDataObject, String> {
    let first = paths
        .first()
        .ok_or_else(|| "데이터 개체를 만들 항목이 없습니다".to_string())?;
    let parent = first
        .parent()
        .ok_or_else(|| format!("부모 경로가 없습니다: {}", first.display()))?;
    unsafe {
        let mut parent_pidl = std::ptr::null_mut();
        SHParseDisplayName(
            PCWSTR(wide_path(parent).as_ptr()),
            None::<&IBindCtx>,
            &mut parent_pidl,
            0,
            None,
        )
        .map_err(|err| format!("부모 PIDL 생성 실패: {err}"))?;
        let mut absolute_pidls = Vec::with_capacity(paths.len());
        for path in paths {
            let mut pidl = std::ptr::null_mut();
            SHParseDisplayName(
                PCWSTR(wide_path(path).as_ptr()),
                None::<&IBindCtx>,
                &mut pidl,
                0,
                None,
            )
            .map_err(|err| format!("PIDL 생성 실패 {}: {err}", path.display()))?;
            absolute_pidls.push(pidl);
        }
        let children: Vec<*const _> = absolute_pidls
            .iter()
            .map(|pidl| ILFindLastID(*pidl) as *const _)
            .collect();
        let data: IDataObject = SHCreateDataObject(
            Some(parent_pidl as *const _),
            Some(&children),
            None::<&IDataObject>,
        )
        .map_err(|err| format!("셸 데이터 개체 생성 실패: {err}"))?;
        for pidl in absolute_pidls {
            ILFree(Some(pidl as *const _));
        }
        ILFree(Some(parent_pidl as *const _));
        Ok(data)
    }
}

unsafe fn paths_from_data_object(data: &IDataObject) -> Result<Vec<PathBuf>, String> {
    unsafe {
        let array: IShellItemArray = SHCreateShellItemArrayFromDataObject(data)
            .map_err(|err| format!("셸 항목 배열 생성 실패: {err}"))?;
        let count = array
            .GetCount()
            .map_err(|err| format!("셸 항목 수 확인 실패: {err}"))?;
        let mut paths = Vec::with_capacity(count as usize);
        for index in 0..count {
            let item = array
                .GetItemAt(index)
                .map_err(|err| format!("셸 항목 읽기 실패: {err}"))?;
            let name: PWSTR = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|err| format!("파일 경로 확인 실패: {err}"))?;
            let path = name.to_string().map(PathBuf::from).map_err(|err| {
                CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
                format!("파일 경로 변환 실패: {err}")
            })?;
            CoTaskMemFree(Some(name.0 as *const core::ffi::c_void));
            paths.push(path);
        }
        Ok(paths)
    }
}

fn set_drop_effect_format(data: &IDataObject, name: PCWSTR, effect: u32) -> Result<(), String> {
    unsafe {
        let format = windows::Win32::System::DataExchange::RegisterClipboardFormatW(name);
        if format == 0 {
            return Err("드롭 효과 형식을 등록할 수 없습니다".to_string());
        }
        let global = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<u32>())
            .map_err(|err| format!("드롭 효과 메모리 할당 실패: {err}"))?;
        let pointer = GlobalLock(global);
        if pointer.is_null() {
            let _ = GlobalFree(Some(global));
            return Err("드롭 효과 메모리를 잠글 수 없습니다".to_string());
        }
        std::ptr::write_unaligned(pointer as *mut u32, effect);
        let _ = GlobalUnlock(global);
        let medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: global },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        let format_etc = FORMATETC {
            cfFormat: format as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        if let Err(err) = data.SetData(&format_etc, &medium, true) {
            let _ = GlobalFree(Some(global));
            return Err(format!("드롭 효과 설정 실패: {err}"));
        }
        Ok(())
    }
}


#[implement(IDropTarget)]
struct DropTarget {
    find_site: Box<dyn Fn(i32, i32) -> Option<DropSite>>,
    notify: Box<dyn Fn(DropEvent)>,
    session: RefCell<Option<DropSession>>,
}

struct DropSession {
    items: DropItems,
    allowed: DROPEFFECT,
}

enum DropItems {
    Paths(Vec<PathBuf>),
    DeferredFiles,
}

impl DropSession {
    fn new(data: &IDataObject, allowed: DROPEFFECT) -> Option<Self> {
        let virtual_files = [CFSTR_FILEDESCRIPTORW, CFSTR_FILEDESCRIPTORA]
            .into_iter()
            .map(|name| unsafe { RegisterClipboardFormatW(name) })
            .any(|format| supports_drop_format(data, format));
        let file_drop = supports_drop_format(data, u32::from(CF_HDROP.0));
        let asynchronous_file = file_drop
            && data.cast::<IDataObjectAsyncCapability>().is_ok_and(|operation| unsafe {
                operation.GetAsyncMode().is_ok_and(|enabled| enabled.as_bool())
            });
        // WebView2 can advertise CF_HDROP before it has downloaded the file.
        // Let the destination's shell target start the asynchronous operation.
        let items = if asynchronous_file || (virtual_files && !file_drop) {
            DropItems::DeferredFiles
        } else {
            match unsafe { paths_from_data_object(data) } {
                Ok(paths) if !paths.is_empty() => DropItems::Paths(paths),
                _ if virtual_files || file_drop => DropItems::DeferredFiles,
                _ => return None,
            }
        };
        Some(Self {
            items,
            allowed: DROPEFFECT(allowed.0 & FILE_DROP_EFFECTS.0),
        })
    }

    fn effect(&self, destination: &Path, keys: MODIFIERKEYS_FLAGS) -> DROPEFFECT {
        let can_copy = self.allowed.0 & DROPEFFECT_COPY.0 != 0;
        let ctrl = keys.0 & MK_CONTROL.0 != 0;
        let shift = keys.0 & MK_SHIFT.0 != 0;
        let DropItems::Paths(paths) = &self.items else {
            return if can_copy && !shift {
                DROPEFFECT_COPY
            } else {
                DROPEFFECT_NONE
            };
        };
        if paths.iter().any(|source| contains_path(source, destination)) {
            return DROPEFFECT_NONE;
        }
        let can_move = self.allowed.0 & DROPEFFECT_MOVE.0 != 0;
        let same_volume = paths.iter().all(|source| {
            source
                .components()
                .next()
                .zip(destination.components().next())
                .is_some_and(|(source, dest)| {
                    source.as_os_str().eq_ignore_ascii_case(dest.as_os_str())
                })
        });
        let effect = match (ctrl, shift) {
            (true, false) if can_copy => DROPEFFECT_COPY,
            (false, true) if can_move => DROPEFFECT_MOVE,
            (false, false) if can_move && (same_volume || !can_copy) => DROPEFFECT_MOVE,
            (false, false) if can_copy => DROPEFFECT_COPY,
            _ => DROPEFFECT_NONE,
        };
        if effect == DROPEFFECT_MOVE
            && paths.iter().all(|source| {
                source.parent().is_some_and(|parent| {
                    contains_path(parent, destination) && contains_path(destination, parent)
                })
            })
        {
            return DROPEFFECT_NONE;
        }
        effect
    }
}

fn supports_drop_format(data: &IDataObject, format: u32) -> bool {
    format != 0 && unsafe {
        data.QueryGetData(&FORMATETC {
            cfFormat: format as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        })
        .is_ok()
    }
}

fn shell_folder_drop_target(destination: &Path, owner: HWND) -> windows::core::Result<IDropTarget> {
    let path = wide_path(destination);
    unsafe {
        let mut pidl = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(path.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None)?;
        let mut child = std::ptr::null_mut();
        let result = SHBindToParent::<IShellFolder>(pidl, Some(&mut child))
            .and_then(|parent| parent.GetUIObjectOf(owner, &[child as *const _], None));
        ILFree(Some(pidl));
        result
    }
}

fn copy_deferred_files(
    data: &IDataObject,
    destination: &Path,
    keys: MODIFIERKEYS_FLAGS,
    point: POINTL,
) -> Result<(), String> {
    let target = shell_folder_drop_target(destination, hwnd()?)
        .map_err(|err| format!("대상 폴더의 드롭 처리기를 열 수 없습니다: {err}"))?;
    // Only offer copy so exporting mail cannot move or delete it in the source.
    let keys = keys | MK_CONTROL;
    let mut effect = DROPEFFECT_COPY;
    unsafe {
        target.DragEnter(data, keys, point, &mut effect)
            .map_err(|err| format!("대상 폴더에서 드롭을 시작할 수 없습니다: {err}"))?;
        if effect.0 & DROPEFFECT_COPY.0 == 0 {
            let _ = target.DragLeave();
            return Err("대상 폴더에서 이 항목을 복사할 수 없습니다".to_string());
        }
        effect = DROPEFFECT_COPY;
        target.Drop(data, keys, point, &mut effect)
            .map_err(|err| format!("파일을 저장할 수 없습니다: {err}"))?;
    }
    let transfer_started = data
        .cast::<IDataObjectAsyncCapability>()
        .is_ok_and(|operation| unsafe {
            operation.InOperation().is_ok_and(|started| started.as_bool())
        });
    if effect.0 & DROPEFFECT_COPY.0 == 0 && !transfer_started {
        return Err("Windows에서 파일 저장을 완료하지 않았습니다".to_string());
    }
    Ok(())
}

fn contains_path(parent: &Path, path: &Path) -> bool {
    let mut components = path.components();
    parent.components().all(|part| {
        components
            .next()
            .is_some_and(|next| part.as_os_str().eq_ignore_ascii_case(next.as_os_str()))
    })
}

impl DropTarget {
    fn site_at(&self, point: POINTL) -> Option<DropSite> {
        let mut client = POINT {
            x: point.x,
            y: point.y,
        };
        if !unsafe { ScreenToClient(window_handle()?, &mut client) }.as_bool() {
            return None;
        }
        (self.find_site)(client.x, client.y)
    }

    fn update_hover(&self, keys: MODIFIERKEYS_FLAGS, point: POINTL, effect: *mut DROPEFFECT) {
        let current = self.site_at(point);
        let chosen = self
            .session
            .borrow()
            .as_ref()
            .zip(current.as_ref())
            .map_or(DROPEFFECT_NONE, |(session, site)| {
                session.effect(&site.path, keys)
            });
        unsafe { *effect = chosen };
        (self.notify)(DropEvent::Hover(
            current.filter(|_| chosen != DROPEFFECT_NONE),
        ));
    }
}

impl IDropTarget_Impl for DropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.session.take();
        let allowed = unsafe { *effect };
        self.session.replace(
            data.as_ref()
                .and_then(|data| DropSession::new(data, allowed)),
        );
        self.update_hover(keys, *point, effect);
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        self.update_hover(keys, *point, effect);
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        self.session.take();
        (self.notify)(DropEvent::Hover(None));
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        (self.notify)(DropEvent::Hover(None));
        unsafe { *effect = DROPEFFECT_NONE };
        let session = self.session.take();
        let (Some(session), Some(site), Some(data)) = (session, self.site_at(*point), data.as_ref())
        else {
            return Ok(());
        };
        let chosen = session.effect(&site.path, keys);
        if chosen == DROPEFFECT_NONE {
            return Ok(());
        }
        match session.items {
            DropItems::Paths(paths) => {
                if chosen == DROPEFFECT_MOVE {
                    // The target moves the originals. The source must never delete them.
                    let _ =
                        set_drop_effect_format(data, CFSTR_PERFORMEDDROPEFFECT, DROPEFFECT_NONE.0);
                } else {
                    unsafe { *effect = DROPEFFECT_COPY };
                }
                (self.notify)(DropEvent::Transfer {
                    paths,
                    destination: site.path,
                    copy: chosen == DROPEFFECT_COPY,
                });
            }
            DropItems::DeferredFiles => {
                let result = copy_deferred_files(data, &site.path, keys, *point);
                if result.is_ok() {
                    unsafe { *effect = DROPEFFECT_COPY };
                }
                (self.notify)(DropEvent::ShellCopy {
                    destination: site.path,
                    result,
                });
            }
        }
        Ok(())
    }
}

#[implement(IDropSource)]
struct DropSource;

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(
        &self,
        escape: CoreBOOL,
        keys: MODIFIERKEYS_FLAGS,
    ) -> windows::core::HRESULT {
        if escape.as_bool() {
            return windows::Win32::Foundation::DRAGDROP_S_CANCEL;
        }
        if keys.0 & MK_LBUTTON.0 == 0 {
            windows::Win32::Foundation::DRAGDROP_S_DROP
        } else {
            windows::Win32::Foundation::S_OK
        }
    }

    fn GiveFeedback(&self, _effect: DROPEFFECT) -> windows::core::HRESULT {
        windows::Win32::Foundation::DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileOperation, file_operation};

    #[test]
    fn native_folder_drop_copies_and_moves_selected_items() {
        let root = std::env::temp_dir().join(format!("winfinder-drop-{}", std::process::id()));
        let source = root.join("source");
        let destination = root.join("destination");
        let file = source.join("dragged file.txt");
        let folder = source.join("dragged folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::write(&file, "test file").unwrap();
        std::fs::write(folder.join("nested.txt"), "test folder").unwrap();
        unsafe { OleInitialize(None) }.unwrap();

        let items = [file.clone(), folder.clone()];
        let data = create_data_object(&items).unwrap();
        let session = DropSession::new(&data, FILE_DROP_EFFECTS).unwrap();
        assert_eq!(session.effect(&folder, MK_CONTROL), DROPEFFECT_NONE);
        assert_eq!(session.effect(&source, MK_SHIFT), DROPEFFECT_NONE);
        assert_eq!(session.effect(&destination, MK_CONTROL), DROPEFFECT_COPY);
        assert_eq!(session.effect(&destination, MK_SHIFT), DROPEFFECT_MOVE);
        let DropItems::Paths(paths) = session.items else {
            panic!("expected a file system drop");
        };
        assert_eq!(paths, items);
        drop(data);
        unsafe { OleUninitialize() };

        let copied_file = destination.join("dragged file.txt");
        let copied_folder = destination.join("dragged folder");
        file_operation::perform(&FileOperation::Copy {
            items: paths.clone(),
            destination: destination.clone(),
        })
        .unwrap();
        assert!(file.is_file() && folder.is_dir());
        assert!(copied_file.is_file() && copied_folder.join("nested.txt").is_file());
        std::fs::remove_file(&copied_file).unwrap();
        std::fs::remove_dir_all(&copied_folder).unwrap();

        file_operation::perform(&FileOperation::Move {
            items: paths,
            destination,
        })
        .unwrap();
        assert!(!file.exists() && !folder.exists());
        assert!(copied_file.is_file() && copied_folder.join("nested.txt").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }
}

pub fn center_on_primary_monitor() {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY, MONITORINFO};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
    let Some(hwnd) = window_handle() else { return };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut rect = RECT::default();
        if !GetMonitorInfoW(monitor, &mut info).as_bool() || GetWindowRect(hwnd, &mut rect).is_err() { return; }
        let area = info.rcWork;
        let width = (rect.right - rect.left).min(area.right - area.left);
        let height = (rect.bottom - rect.top).min(area.bottom - area.top);
        let _ = SetWindowPos(hwnd, None, area.left + (area.right - area.left - width) / 2,
            area.top + (area.bottom - area.top - height) / 2, width, height, SWP_NOACTIVATE | SWP_NOZORDER);
    }
}

pub fn launch_file(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NOASYNC, SEE_MASK_FLAG_NO_UI};
    use windows::Win32::System::Threading::WaitForInputIdle;
    use windows::Win32::Foundation::CloseHandle;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(|err| err.to_string())?;
        let result = (|| {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
                lpFile: PCWSTR(wide.as_ptr()), nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            ShellExecuteExW(&mut info).map_err(|err| err.to_string())?;
            if !info.hProcess.is_invalid() {
                let _ = WaitForInputIdle(info.hProcess, 10_000);
                let _ = CloseHandle(info.hProcess);
            }
            Ok(())
        })();
        CoUninitialize();
        result
    }
}

/// Extract the same resource icon used in Explorer's Status column.
pub fn status_icon(reference: &str, size: u32) -> Option<(Vec<u8>, u32, u32)> {
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, CreateDIBSection, DeleteDC,
        DeleteObject, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ};
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::UI::Shell::SHDefExtractIconW;
    use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, DestroyIcon, HICON, DI_NORMAL};
    let (file, index) = reference.rsplit_once(',')?;
    let index: i32 = index.trim().parse().ok()?;
    let file: Vec<u16> = file.trim().trim_start_matches('@').trim_matches('"').encode_utf16().chain(Some(0)).collect();
    let size = size.clamp(16, 128);
    unsafe {
        let count = ExpandEnvironmentStringsW(PCWSTR(file.as_ptr()), None);
        if count == 0 || count > 32768 { return None; }
        let mut expanded = vec![0u16; count as usize];
        if ExpandEnvironmentStringsW(PCWSTR(file.as_ptr()), Some(&mut expanded)) != count { return None; }
        let mut icon = HICON::default();
        SHDefExtractIconW(PCWSTR(expanded.as_ptr()), index, 0, Some(&mut icon), None, size).ok().ok()?;
        if icon.0.is_null() { return None; }
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() { let _ = DestroyIcon(icon); return None; }
        let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32, biHeight: -(size as i32), biPlanes: 1, biBitCount: 32,
            biCompression: BI_RGB.0, ..Default::default()
        }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) => bitmap,
            Err(_) => { let _ = DestroyIcon(icon); let _ = DeleteDC(dc); return None; }
        };
        let previous = SelectObject(dc, HGDIOBJ(bitmap.0));
        let length = (size * size * 4) as usize;
        std::ptr::write_bytes(bits.cast::<u8>(), 0, length);
        let drawn = DrawIconEx(dc, 0, 0, icon, size as i32, size as i32, 0, None, DI_NORMAL).is_ok();
        let mut pixels = std::slice::from_raw_parts(bits.cast::<u8>(), length).to_vec();
        SelectObject(dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(icon);
        if !drawn { return None; }
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            let alpha = u32::from(pixel[3]);
            if alpha > 0 { for color in &mut pixel[..3] { *color = ((u32::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8; } }
        }
        Some((pixels, size, size))
    }
}
