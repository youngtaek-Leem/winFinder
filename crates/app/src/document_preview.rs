use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use winfinder_shell::PreviewNavigationCallback;

type Bounds = (i32, i32, i32, i32);
enum Command {
    Open {
        epoch: u64,
        path: PathBuf,
        bounds: Bounds,
        title: String,
        on_close: Arc<dyn Fn() + Send + Sync>,
        on_find: Option<Arc<dyn Fn() + Send + Sync>>,
        on_navigate: Option<PreviewNavigationCallback>,
        queued_at: Instant,
    },
    Update {
        epoch: u64,
        bounds: Bounds,
        visible: bool,
    },
    Close,
}
enum Event {
    Started(u64),
    Prepared(u64),
    Finished(u64, Result<(), String>),
}
pub struct DocumentPreviewWorker {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    epoch: Arc<AtomicU64>,
    active: Option<u64>,
    last_update: Option<(Bounds, bool)>,
    rendering: bool,
    prepared: bool,
}
impl DocumentPreviewWorker {
    pub fn new(repaint: eframe::egui::Context) -> Self {
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let current = epoch.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            let initialized = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
                .ok()
            };
            #[cfg(not(windows))]
            let initialized: Result<(), windows_placeholder::Error> = Ok(());
            let mut host: Option<winfinder_shell::ShellPreviewHost> = None;
            let timing = std::env::var_os("WINFINDER_PREVIEW_TIMING").is_some();
            let mut opened_at: Option<Instant> = None;
            loop {
                #[cfg(windows)]
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
                    };
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                let command = match commands.recv_timeout(Duration::from_millis(10)) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                match command {
                    Command::Close => {
                        host = None;
                        opened_at = None;
                    }
                    Command::Open {
                        epoch,
                        path,
                        bounds,
                        title,
                        on_close,
                        on_find,
                        on_navigate,
                        queued_at,
                    } => {
                        if current.load(Ordering::Acquire) != epoch {
                            continue;
                        }
                        host = None;
                        opened_at = None;
                        if current.load(Ordering::Acquire) != epoch {
                            continue;
                        }
                        if timing {
                            eprintln!(
                                "preview timing: worker queue={:.1}ms",
                                queued_at.elapsed().as_secs_f64() * 1000.0
                            );
                        }
                        if events.send(Event::Started(epoch)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                        let result = if let Err(err) = &initialized {
                            Err(format!("COM 초기화 실패: {err}"))
                        } else {
                            winfinder_shell::ShellPreviewHost::open_hidden_in_window(
                                &path,
                                bounds,
                                on_close,
                                &title,
                                on_find,
                                on_navigate,
                            )
                        };
                        if current.load(Ordering::Acquire) != epoch {
                            continue;
                        }
                        let event = match result {
                            Ok(opened) => {
                                host = Some(opened);
                                opened_at = Some(Instant::now());
                                Event::Prepared(epoch)
                            }
                            Err(error) => Event::Finished(epoch, Err(error)),
                        };
                        if events.send(event).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                    Command::Update {
                        epoch,
                        bounds,
                        visible,
                    } => {
                        if current.load(Ordering::Acquire) == epoch
                            && let Some(host) = host.as_mut()
                        {
                            match host.update(bounds, visible) {
                                Ok(()) if visible && let Some(at) = opened_at.take() => {
                                    if timing {
                                        eprintln!(
                                            "preview timing: ready to host shown={:.1}ms",
                                            at.elapsed().as_secs_f64() * 1000.0
                                        );
                                    }
                                    let _ = events.send(Event::Finished(epoch, Ok(())));
                                    repaint.request_repaint();
                                }
                                Ok(()) => {}
                                Err(error) => {
                                    let _ = events.send(Event::Finished(epoch, Err(error)));
                                    repaint.request_repaint();
                                }
                            }
                        }
                    }
                }
            }
            drop(host);
            #[cfg(windows)]
            if initialized.is_ok() {
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
            }
        });
        Self {
            tx,
            rx,
            epoch,
            active: None,
            last_update: None,
            rendering: false,
            prepared: false,
        }
    }
    pub fn start(
        &mut self,
        path: PathBuf,
        bounds: Bounds,
        title: String,
        on_close: Arc<dyn Fn() + Send + Sync>,
        on_find: Option<Arc<dyn Fn() + Send + Sync>>,
        on_navigate: Option<PreviewNavigationCallback>,
    ) {
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.active = Some(epoch);
        self.last_update = None;
        self.rendering = false;
        self.prepared = false;
        let _ = self.tx.send(Command::Open {
            epoch,
            path,
            bounds,
            title,
            on_close,
            on_find,
            on_navigate,
            queued_at: Instant::now(),
        });
    }
    pub fn close(&mut self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.active = None;
        self.last_update = None;
        self.rendering = false;
        self.prepared = false;
        let _ = self.tx.send(Command::Close);
    }
    pub fn active(&self) -> bool {
        self.active.is_some()
    }
    pub fn rendering(&self) -> bool {
        self.rendering
    }
    pub fn prepared(&self) -> bool {
        self.prepared
    }
    pub fn update(&mut self, bounds: Bounds, visible: bool) {
        if let Some(epoch) = self.active
            && self.last_update != Some((bounds, visible))
        {
            self.last_update = Some((bounds, visible));
            let _ = self.tx.send(Command::Update {
                epoch,
                bounds,
                visible,
            });
        }
    }
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let mut result = None;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Started(epoch) if self.active == Some(epoch) => self.rendering = true,
                Event::Prepared(epoch) if self.active == Some(epoch) => self.prepared = true,
                Event::Finished(epoch, finished) if self.active == Some(epoch) => {
                    self.rendering = false;
                    result = Some(finished);
                }
                _ => {}
            }
        }
        result
    }
}
#[cfg(not(windows))]
mod windows_placeholder {
    #[derive(Debug)]
    pub struct Error;
    impl std::fmt::Display for Error {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "unsupported")
        }
    }
}
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        TranslateMessage, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::{PCWSTR, w};

    #[test]
    fn word_handler_runs_on_sta_and_discards_cancelled_open() {
        let Some(path) = std::env::var_os("WINFINDER_TEST_WORD") else {
            return;
        };
        let title = format!("winFinder worker test {}", std::process::id());
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(wide.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("test window");
        let mut worker = DocumentPreviewWorker::new(eframe::egui::Context::default());
        let on_close: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        worker.start(
            path.clone().into(),
            (0, 0, 700, 500),
            title.clone(),
            on_close.clone(),
            None,
            None,
        );
        worker.close();
        worker.start(path.into(), (0, 0, 700, 500), title, on_close, None, None);
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut result = None;
        while Instant::now() < deadline {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if let Some(event) = worker.poll() {
                result = Some(event);
                break;
            }
            if worker.prepared() {
                worker.update((0, 0, 700, 500), true);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(result, Some(Ok(()))), "handler result: {result:?}");
        worker.update((0, 0, 600, 400), true);
        worker.close();
        drop(worker);
        std::thread::sleep(Duration::from_millis(100));
        unsafe {
            let _ = DestroyWindow(parent);
        }
    }
    #[test]
    fn closing_parent_during_word_load_is_responsive() {
        let Some(path) = std::env::var_os("WINFINDER_TEST_WORD_LARGE") else {
            return;
        };
        let title = format!("winFinder cancel test {}", std::process::id());
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR(wide.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                800,
                600,
                None,
                None,
                None,
                None,
            )
        }
        .expect("test window");
        let mut worker = DocumentPreviewWorker::new(eframe::egui::Context::default());
        worker.start(
            path.into(),
            (0, 0, 700, 500),
            title,
            Arc::new(|| {}),
            None,
            None,
        );
        let until = Instant::now() + Duration::from_millis(350);
        while Instant::now() < until {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let started = Instant::now();
        worker.close();
        unsafe {
            let _ = DestroyWindow(parent);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "close took {:?}",
            started.elapsed()
        );
    }
}
