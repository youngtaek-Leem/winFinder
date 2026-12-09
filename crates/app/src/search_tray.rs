use eframe::egui;
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicIsize, Ordering},
    mpsc::{self, Receiver, Sender},
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const UPDATE: u32 = WM_APP + 1;
const ICON_MESSAGE: u32 = WM_APP + 2;
const STOP: u32 = WM_APP + 3;
const SHORTCUT_ID: i32 = 1;

pub(crate) enum Event {
    Search,
    Show,
    Exit,
    IconError,
}

#[derive(Default)]
struct Shared {
    window: AtomicIsize,
    enabled: AtomicBool,
    active: AtomicBool,
    stopped: AtomicBool,
}

pub(crate) struct Tray {
    shared: Arc<Shared>,
    rx: Receiver<Event>,
}

impl Tray {
    pub fn new(ctx: &egui::Context, enabled: bool) -> Self {
        let shared = Arc::new(Shared::default());
        shared.enabled.store(enabled, Ordering::Relaxed);
        let ctx = ctx.clone();
        let (tx, rx) = mpsc::channel();
        let worker = shared.clone();
        std::thread::spawn(move || {
            // All window and icon operations take place on this message-pump thread.
            if unsafe { run(worker, tx.clone(), ctx.clone()) }.is_err() && enabled {
                dispatch(&tx, &ctx, Event::IconError);
            }
        });
        Self { shared, rx }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.shared.enabled.store(enabled, Ordering::Relaxed);
        self.post(UPDATE);
    }

    pub fn active(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }

    pub fn event(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    fn post(&self, message: u32) {
        let address = self.shared.window.load(Ordering::Acquire);
        if address != 0 {
            // PostMessage stores the handle value and leaves processing to its owner.
            let _ = unsafe {
                PostMessageW(Some(HWND(address as *mut _)), message, WPARAM(0), LPARAM(0))
            };
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.post(STOP);
    }
}

struct Worker {
    shared: Arc<Shared>,
    tx: Sender<Event>,
    ctx: egui::Context,
    icon: NOTIFYICONDATAW,
    taskbar_created: u32,
}

thread_local! {
    static WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

unsafe fn run(
    shared: Arc<Shared>,
    tx: Sender<Event>,
    ctx: egui::Context,
) -> windows::core::Result<()> {
    // The class name and title are static. The callback and message pump share this thread.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let instance = HINSTANCE(module.0);
        let class = w!("winFinderSearchTray");
        let win_class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: class,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        RegisterClassW(&win_class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            w!("winFinder Search"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?;
        let hicon = LoadIconW(Some(instance), PCWSTR(1_usize as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))?;
        let mut icon = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: ICON_MESSAGE,
            hIcon: hicon,
            ..Default::default()
        };
        for (target, code) in icon.szTip.iter_mut().zip("winFinder".encode_utf16()) {
            *target = code;
        }
        let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
        WORKER.with(|worker| {
            *worker.borrow_mut() = Some(Worker {
                shared: shared.clone(),
                tx,
                ctx,
                icon,
                taskbar_created,
            })
        });
        shared.window.store(window.0 as isize, Ordering::Release);
        if shared.stopped.load(Ordering::Acquire) {
            let _ = DestroyWindow(window);
            return Ok(());
        }
        update_icon(false);
        let registered = RegisterHotKey(
            Some(window),
            SHORTCUT_ID,
            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
            u32::from(b'F'),
        )
        .is_ok();
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
        if registered {
            let _ = UnregisterHotKey(Some(window), SHORTCUT_ID);
        }
        shared.window.store(0, Ordering::Release);
        WORKER.with(|worker| worker.borrow_mut().take());
    }
    Ok(())
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        UPDATE => update_icon(false),
        WM_HOTKEY if wparam.0 == SHORTCUT_ID as usize => notify(Event::Search),
        ICON_MESSAGE => match lparam.0 as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => notify(Event::Search),
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(window),
            _ => {}
        },
        STOP => {
            let _ = unsafe { DestroyWindow(window) };
        }
        WM_DESTROY => {
            WORKER.with(|worker| {
                if let Some(worker) = worker.borrow().as_ref() {
                    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &worker.icon) };
                    worker.shared.active.store(false, Ordering::Release);
                }
            });
            unsafe { PostQuitMessage(0) };
        }
        _ => {
            let taskbar_restart = WORKER.with(|worker| {
                worker.borrow().as_ref().is_some_and(|worker| {
                    worker.taskbar_created != 0 && worker.taskbar_created == message
                })
            });
            if taskbar_restart {
                update_icon(true);
            }
            return unsafe { DefWindowProcW(window, message, wparam, lparam) };
        }
    }
    LRESULT(0)
}

fn update_icon(restart: bool) {
    WORKER.with(|worker| {
        if let Some(worker) = worker.borrow().as_ref() {
            let enabled = worker.shared.enabled.load(Ordering::Relaxed);
            let active = !restart && worker.shared.active.load(Ordering::Relaxed);
            if enabled != active {
                let op = if enabled { NIM_ADD } else { NIM_DELETE };
                let updated = unsafe { Shell_NotifyIconW(op, &worker.icon) }.as_bool();
                worker
                    .shared
                    .active
                    .store(updated && enabled, Ordering::Release);
                if enabled && !updated {
                    dispatch(&worker.tx, &worker.ctx, Event::IconError);
                }
            }
        }
    });
}

fn dispatch(tx: &Sender<Event>, ctx: &egui::Context, event: Event) {
    let _ = tx.send(event);
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

fn notify(event: Event) {
    WORKER.with(|worker| {
        if let Some(worker) = worker.borrow().as_ref() {
            dispatch(&worker.tx, &worker.ctx, event);
        }
    });
}

fn menu(window: HWND) {
    // The menu handle stays on the window thread and is destroyed after TrackPopupMenu returns.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("파일 검색"));
        let _ = AppendMenuW(menu, MF_STRING, 2, w!("winFinder 열기"));
        let _ = AppendMenuW(menu, MF_STRING, 3, w!("종료"));
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(window);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        match selected.0 {
            1 => notify(Event::Search),
            2 => notify(Event::Show),
            3 => notify(Event::Exit),
            _ => {}
        }
    }
}
