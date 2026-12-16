use std::path::Path;

/// Receives `true` for the next file and `false` for the previous file.
pub type PreviewNavigationCallback = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

#[cfg(windows)]
mod imp {
    use super::{Path, PreviewNavigationCallback};
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use std::time::Instant;
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::System::Com::{
        CLSCTX_LOCAL_SERVER, CoCreateInstance, IStream, STGM_READ, STGM_SHARE_DENY_NONE,
    };
    use windows::Win32::System::Ole::IObjectWithSite;
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_DOWN, VK_MENU, VK_SHIFT, VK_UP,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
    use windows::Win32::UI::Shell::{
        IInitializeWithItem, IPreviewHandler, IPreviewHandlerFrame, IPreviewHandlerFrame_Impl,
        IShellItem, PREVIEWHANDLERFRAMEINFO, SHCreateItemFromParsingName, SHCreateStreamOnFileW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, FindWindowW, HACCEL, MSG, SW_HIDE, SW_SHOWNA,
        SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_KEYDOWN,
        WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_VISIBLE,
    };
    use windows::core::{GUID, HRESULT, Interface, PCWSTR, implement, w};

    const PREVIEW_HANDLER_SUBKEY: &str = r"shellex\{8895b1c6-b41f-4c1c-a562-0d564250836f}";

    #[implement(IPreviewHandlerFrame)]
    struct PreviewFrame {
        on_close: Arc<dyn Fn() + Send + Sync>,
        on_find: Option<Arc<dyn Fn() + Send + Sync>>,
        on_navigate: Option<PreviewNavigationCallback>,
    }

    impl IPreviewHandlerFrame_Impl for PreviewFrame_Impl {
        fn GetWindowContext(&self) -> windows::core::Result<PREVIEWHANDLERFRAMEINFO> {
            Ok(PREVIEWHANDLERFRAMEINFO {
                haccel: HACCEL(std::ptr::null_mut()),
                cAccelEntries: 0,
            })
        }

        fn TranslateAccelerator(&self, message: *const MSG) -> windows::core::Result<()> {
            if let Some(message) = unsafe { message.as_ref() }
                && message.message == WM_KEYDOWN
            {
                if message.wParam.0 == 0x1b {
                    (self.on_close)();
                    return Ok(());
                }
                if message.wParam.0 == b'F' as usize
                    && let Some(on_find) = &self.on_find
                    && unsafe {
                        GetKeyState(i32::from(VK_CONTROL.0)) < 0
                            && GetKeyState(i32::from(VK_SHIFT.0)) >= 0
                            && GetKeyState(i32::from(VK_MENU.0)) >= 0
                    }
                {
                    on_find();
                    return Ok(());
                }
                let key = message.wParam.0;
                if let Some(on_navigate) = &self.on_navigate
                    && (key == usize::from(VK_UP.0) || key == usize::from(VK_DOWN.0))
                    && unsafe {
                        GetKeyState(i32::from(VK_CONTROL.0)) >= 0
                            && GetKeyState(i32::from(VK_SHIFT.0)) >= 0
                            && GetKeyState(i32::from(VK_MENU.0)) >= 0
                    }
                {
                    on_navigate(key == usize::from(VK_DOWN.0));
                    return Ok(());
                }
            }
            Err(windows::core::Error::from_hresult(HRESULT(1)))
        }
    }

    #[cfg(test)]
    #[test]
    fn forwarded_vertical_arrows_request_the_previous_and_next_file() {
        use windows::Win32::Foundation::WPARAM;

        let (requests, received) = std::sync::mpsc::channel();
        let frame: IPreviewHandlerFrame = PreviewFrame {
            on_close: Arc::new(|| {}),
            on_find: None,
            on_navigate: Some(Arc::new(move |next| requests.send(next).unwrap())),
        }
        .into();
        for key in [VK_UP, VK_DOWN] {
            let message = MSG {
                message: WM_KEYDOWN,
                wParam: WPARAM(usize::from(key.0)),
                ..Default::default()
            };
            unsafe { frame.TranslateAccelerator(&message) }.unwrap();
        }
        assert_eq!(received.try_iter().collect::<Vec<_>>(), [false, true]);
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    fn supported_family(path: &Path) -> bool {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        matches!(
            extension.to_ascii_lowercase().as_str(),
            "doc"
                | "docx"
                | "docm"
                | "dot"
                | "dotx"
                | "dotm"
                | "xls"
                | "xlsx"
                | "xlsm"
                | "xlsb"
                | "xlt"
                | "xltx"
                | "xltm"
                | "ppt"
                | "pptx"
                | "pptm"
                | "pps"
                | "ppsx"
                | "ppsm"
                | "pot"
                | "potx"
                | "potm"
                | "vsd"
                | "vsdx"
                | "vsdm"
                | "vss"
                | "vssx"
                | "vssm"
                | "vst"
                | "vstx"
                | "vstm"
                | "vdx"
        )
    }

    fn read_registration(key: &str) -> Option<String> {
        let key: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
        let mut value = [0u16; 256];
        let mut bytes = std::mem::size_of_val(&value) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CLASSES_ROOT,
                PCWSTR(key.as_ptr()),
                PCWSTR::null(),
                RRF_RT_REG_SZ,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if result.0 != 0 {
            return None;
        }
        let end = value.iter().position(|&ch| ch == 0).unwrap_or(value.len());
        Some(String::from_utf16_lossy(&value[..end]))
    }

    fn registered_handler(path: &Path) -> Option<GUID> {
        if !supported_family(path) {
            return None;
        }
        let extension = format!(".{}", path.extension()?.to_string_lossy());
        let clsid =
            read_registration(&format!("{extension}\\{PREVIEW_HANDLER_SUBKEY}")).or_else(|| {
                let prog_id = read_registration(&extension)?;
                read_registration(&format!("{prog_id}\\{PREVIEW_HANDLER_SUBKEY}"))
            })?;
        GUID::try_from(clsid.trim_start_matches('{').trim_end_matches('}')).ok()
    }

    pub fn preview_handler_available(path: &Path) -> bool {
        registered_handler(path).is_some()
    }

    pub struct ShellPreviewHost {
        handler: IPreviewHandler,
        host: HWND,
        site: Option<IPreviewHandlerFrame>,
        _stream: Option<IStream>,
        _item: Option<IShellItem>,
        rect: (i32, i32, i32, i32),
        visible: bool,
        timing_started: Option<Instant>,
    }

    impl ShellPreviewHost {
        pub fn open(
            path: &Path,
            rect: (i32, i32, i32, i32),
            on_close: Arc<dyn Fn() + Send + Sync>,
        ) -> Result<Self, String> {
            Self::open_with_parent(
                path,
                rect,
                on_close,
                None,
                None,
                super::super::platform::window_handle().ok_or("창 핸들을 찾을 수 없습니다")?,
                true,
            )
        }

        pub fn open_in_window(
            path: &Path,
            rect: (i32, i32, i32, i32),
            on_close: Arc<dyn Fn() + Send + Sync>,
            title: &str,
        ) -> Result<Self, String> {
            let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let parent = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) }
                .map_err(|_| "미리보기 창 핸들을 찾을 수 없습니다")?;
            Self::open_with_parent(path, rect, on_close, None, None, parent, true)
        }

        pub fn open_hidden_in_window(
            path: &Path,
            rect: (i32, i32, i32, i32),
            on_close: Arc<dyn Fn() + Send + Sync>,
            title: &str,
            on_find: Option<Arc<dyn Fn() + Send + Sync>>,
            on_navigate: Option<PreviewNavigationCallback>,
        ) -> Result<Self, String> {
            let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
            let parent = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) }
                .map_err(|_| "미리보기 창 핸들을 찾을 수 없습니다")?;
            Self::open_with_parent(path, rect, on_close, on_find, on_navigate, parent, false)
        }

        fn open_with_parent(
            path: &Path,
            rect: (i32, i32, i32, i32),
            on_close: Arc<dyn Fn() + Send + Sync>,
            on_find: Option<Arc<dyn Fn() + Send + Sync>>,
            on_navigate: Option<PreviewNavigationCallback>,
            parent: HWND,
            visible: bool,
        ) -> Result<Self, String> {
            let timing = std::env::var_os("WINFINDER_PREVIEW_TIMING").is_some();
            let start = Instant::now();
            let clsid = registered_handler(path).ok_or("등록된 문서 미리보기 핸들러가 없습니다")?;
            let handler: IPreviewHandler =
                unsafe { CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER) }
                    .map_err(|err| format!("미리보기 핸들러 시작 실패: {err}"))?;

            let created = start.elapsed();
            let (stream, item) = initialize_handler(&handler, path)?;
            let initialized = start.elapsed();
            let (x, y, width, height) = rect;
            let style = WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
            let host = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    if visible { style | WS_VISIBLE } else { style },
                    x,
                    y,
                    width.max(1),
                    height.max(1),
                    Some(parent),
                    None,
                    None,
                    None,
                )
            }
            .map_err(|err| format!("미리보기 영역 생성 실패: {err}"))?;
            let site = handler.cast::<IObjectWithSite>().ok().and_then(|site| {
                let frame: IPreviewHandlerFrame = PreviewFrame {
                    on_close,
                    on_find,
                    on_navigate,
                }
                .into();
                unsafe { site.SetSite(&frame) }.ok().map(|_| frame)
            });
            let preview = Self {
                handler,
                host,
                site,
                _stream: stream,
                _item: item,
                rect,
                visible,
                timing_started: timing.then_some(start),
            };
            let client = RECT {
                left: 0,
                top: 0,
                right: width.max(1),
                bottom: height.max(1),
            };
            unsafe { preview.handler.SetWindow(host, &client) }
                .map_err(|err| format!("문서 표시 영역 설정 실패: {err}"))?;
            let configured = start.elapsed();
            unsafe { preview.handler.DoPreview() }
                .map_err(|err| format!("문서 미리보기 실패: {err}"))?;
            if timing {
                let done = start.elapsed();
                eprintln!(
                    "preview timing: create={:.1}ms initialize={:.1}ms setup={:.1}ms DoPreview={:.1}ms total={:.1}ms",
                    created.as_secs_f64() * 1000.0,
                    (initialized - created).as_secs_f64() * 1000.0,
                    (configured - initialized).as_secs_f64() * 1000.0,
                    (done - configured).as_secs_f64() * 1000.0,
                    done.as_secs_f64() * 1000.0
                );
            }
            Ok(preview)
        }

        pub fn update(&mut self, rect: (i32, i32, i32, i32), visible: bool) -> Result<(), String> {
            if visible && self.rect != rect {
                let update_started = self.timing_started.map(|_| Instant::now());
                let (x, y, width, height) = rect;
                unsafe {
                    SetWindowPos(
                        self.host,
                        None,
                        x,
                        y,
                        width.max(1),
                        height.max(1),
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    )
                    .map_err(|err| format!("미리보기 크기 변경 실패: {err}"))?;
                    self.handler
                        .SetRect(&RECT {
                            left: 0,
                            top: 0,
                            right: width.max(1),
                            bottom: height.max(1),
                        })
                        .map_err(|err| format!("문서 표시 영역 변경 실패: {err}"))?;
                }
                if let (Some(preview_started), Some(update_started)) =
                    (self.timing_started, update_started)
                {
                    let same_size = (self.rect.2, self.rect.3) == (width, height);
                    eprintln!(
                        "preview timing: SetRect at={:.1}ms duration={:.1}ms same_size={same_size}",
                        update_started.duration_since(preview_started).as_secs_f64() * 1000.0,
                        update_started.elapsed().as_secs_f64() * 1000.0,
                    );
                }
                self.rect = rect;
            }
            if self.visible != visible {
                let _ = unsafe { ShowWindow(self.host, if visible { SW_SHOWNA } else { SW_HIDE }) };
                self.visible = visible;
            }
            Ok(())
        }
    }

    impl Drop for ShellPreviewHost {
        fn drop(&mut self) {
            unsafe {
                if self.visible {
                    let _ = ShowWindow(self.host, SW_HIDE);
                }
                let unload_started = self.timing_started.map(|_| Instant::now());
                let _ = self.handler.Unload();
                if let Some(unload_started) = unload_started {
                    eprintln!(
                        "preview timing: Unload={:.1}ms",
                        unload_started.elapsed().as_secs_f64() * 1000.0,
                    );
                }
                if self.site.is_some()
                    && let Ok(site) = self.handler.cast::<IObjectWithSite>()
                {
                    let _ = site.SetSite(None::<&windows::core::IUnknown>);
                }
                let _ = DestroyWindow(self.host);
            }
        }
    }

    fn initialize_handler(
        handler: &IPreviewHandler,
        path: &Path,
    ) -> Result<(Option<IStream>, Option<IShellItem>), String> {
        let path_wide = wide_path(path);
        if let Ok(initializer) = handler.cast::<IInitializeWithStream>()
            && let Ok(stream) = unsafe {
                SHCreateStreamOnFileW(
                    PCWSTR(path_wide.as_ptr()),
                    (STGM_READ | STGM_SHARE_DENY_NONE).0,
                )
            }
            && unsafe { initializer.Initialize(&stream, STGM_READ.0) }.is_ok()
        {
            return Ok((Some(stream), None));
        }
        if let Ok(initializer) = handler.cast::<IInitializeWithFile>()
            && unsafe { initializer.Initialize(PCWSTR(path_wide.as_ptr()), STGM_READ.0) }.is_ok()
        {
            return Ok((None, None));
        }
        if let Ok(initializer) = handler.cast::<IInitializeWithItem>() {
            let item: IShellItem = unsafe {
                SHCreateItemFromParsingName(
                    PCWSTR(path_wide.as_ptr()),
                    None::<&windows::Win32::System::Com::IBindCtx>,
                )
            }
            .map_err(|err| format!("문서 항목 생성 실패: {err}"))?;
            unsafe { initializer.Initialize(&item, STGM_READ.0) }
                .map_err(|err| format!("문서 초기화 실패: {err}"))?;
            return Ok((None, Some(item)));
        }
        Err("이 문서를 열 수 있는 미리보기 초기화 방식이 없습니다".to_string())
    }
}

#[cfg(windows)]
pub use imp::{ShellPreviewHost, preview_handler_available};

#[cfg(not(windows))]
pub fn preview_handler_available(_path: &Path) -> bool {
    false
}

#[cfg(not(windows))]
pub struct ShellPreviewHost;

#[cfg(not(windows))]
impl ShellPreviewHost {
    pub fn open_in_window(
        path: &Path,
        rect: (i32, i32, i32, i32),
        on_close: std::sync::Arc<dyn Fn() + Send + Sync>,
        _title: &str,
    ) -> Result<Self, String> {
        Self::open(path, rect, on_close)
    }

    pub fn open_hidden_in_window(
        path: &Path,
        rect: (i32, i32, i32, i32),
        on_close: std::sync::Arc<dyn Fn() + Send + Sync>,
        title: &str,
        _on_find: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
        _on_navigate: Option<PreviewNavigationCallback>,
    ) -> Result<Self, String> {
        Self::open_in_window(path, rect, on_close, title)
    }
    pub fn open(
        _path: &Path,
        _rect: (i32, i32, i32, i32),
        _on_close: std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        Err("Windows 문서 미리보기는 Windows에서만 사용할 수 있습니다".to_string())
    }
    pub fn update(&mut self, _rect: (i32, i32, i32, i32), _visible: bool) -> Result<(), String> {
        Ok(())
    }
}
