//! Run with paths to locally available Office/Visio files to exercise the
//! registered Windows preview handlers without launching the full app.

#[cfg(windows)]
fn main() {
    use std::path::PathBuf;
    use std::sync::Arc;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
    };
    use windows::core::w;

    let paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    assert!(!paths.is_empty(), "pass at least one document path");
    winfinder_shell::init().expect("OLE initialization");
    let parent = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("winFinder preview smoke test"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            900,
            700,
            None,
            None,
            None,
            None,
        )
    }
    .expect("host window");
    winfinder_shell::attach_window(parent.0 as isize);

    let mut failed = false;
    for round in 1..=2 {
        for path in &paths {
            match winfinder_shell::ShellPreviewHost::open(path, (0, 0, 800, 600), Arc::new(|| {})) {
                Ok(mut preview) => {
                    let result = preview
                        .update((0, 0, 600, 450), true)
                        .and_then(|_| preview.update((0, 0, 600, 450), false))
                        .and_then(|_| preview.update((0, 0, 800, 600), true));
                    println!("round {round} {}: {result:?}", path.display());
                    failed |= result.is_err();
                    drop(preview);
                }
                Err(error) => {
                    eprintln!("round {round} {}: {error}", path.display());
                    failed = true;
                }
            }
        }
    }

    unsafe {
        let _ = DestroyWindow(parent);
    }
    winfinder_shell::shutdown();
    assert!(!failed, "one or more preview handlers failed");
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Windows preview handlers are only available on Windows");
}
