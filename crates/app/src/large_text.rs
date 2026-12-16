use crate::preview_filter::{PreviewFilter, RowNumber, Source, preview_row};
use eframe::egui::{self, Color32, FontId, RichText, Ui};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use winfinder_preview::large_text::{self, LineIndex};

const PAGE_LINES: usize = 512;
const LINE_HEIGHT: f32 = 18.0;

enum Command {
    Read(u64, usize),
}

enum Event {
    Progress {
        line_count: u64,
        scanned_bytes: u64,
        complete: bool,
        encoding: String,
    },
    Lines(Vec<(u64, String)>),
    Error(String),
}

pub struct LargeTextView {
    path: PathBuf,
    size: u64,
    encoding: Arc<Mutex<Option<&'static encoding_rs::Encoding>>>,
    tx: Sender<Command>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    lines: BTreeMap<u64, String>,
    requested: Option<(u64, usize)>,
    encoding_name: String,
    line_count: u64,
    indexed_bytes: u64,
    complete: bool,
    error: Option<String>,
    scroll_offset: f32,
    index: Arc<Mutex<LineIndex>>,
    filter: PreviewFilter,
}

impl LargeTextView {
    pub fn new(path: PathBuf, size: u64, repaint: egui::Context) -> Self {
        let index = Arc::new(Mutex::new(LineIndex::new(size)));
        let encoding = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let (event_tx, rx) = channel();
        let (tx, commands) = channel();
        start_indexer(
            path.clone(),
            index.clone(),
            encoding.clone(),
            cancel.clone(),
            event_tx.clone(),
            repaint.clone(),
        );
        start_reader(
            path.clone(),
            index.clone(),
            encoding.clone(),
            cancel.clone(),
            commands,
            event_tx.clone(),
            repaint.clone(),
        );
        start_watcher(path.clone(), cancel.clone(), event_tx, repaint.clone());
        Self {
            path,
            size,
            encoding,
            tx,
            rx,
            cancel,
            lines: BTreeMap::new(),
            requested: None,
            encoding_name: "감지 중".into(),
            line_count: 1,
            indexed_bytes: 0,
            complete: false,
            error: None,
            scroll_offset: 0.0,
            index,
            filter: PreviewFilter::default(),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Progress {
                    line_count,
                    scanned_bytes,
                    complete,
                    encoding,
                } => {
                    self.line_count = line_count.max(1);
                    self.indexed_bytes = scanned_bytes;
                    self.complete = complete;
                    self.encoding_name = encoding;
                    if complete {
                        self.requested = None;
                    }
                }
                Event::Lines(lines) => {
                    for (line, text) in lines {
                        self.lines.insert(line, text);
                    }
                    while self.lines.len() > PAGE_LINES * 3 {
                        if let Some(first) = self.lines.keys().next().copied() {
                            self.lines.remove(&first);
                        }
                    }
                    self.requested = None;
                }
                Event::Error(error) => self.error = Some(error),
            }
        }
        if self.complete {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32, ctx: &egui::Context, find: bool) {
        self.poll(ctx);
        if find {
            self.filter.open_search();
        }
        self.filter.controls(ui);
        if self.cancel.load(Ordering::Relaxed) || (!self.complete && self.error.is_some()) {
            self.filter.cancel();
        } else if self.filter.active() {
            if self.complete
                && let Some(encoding) = *self.encoding.lock().unwrap()
            {
                self.filter.start(ctx, || Source::Text {
                    path: self.path.clone(),
                    encoding,
                    index: self.index.clone(),
                });
            }
            self.filter.show(ui, zoom, self.size, None);
            return;
        }
        if self.complete {
            ui.label(
                RichText::new(format!("{} · {}줄", self.encoding_name, self.line_count))
                    .color(Color32::GRAY)
                    .size(10.0),
            );
        } else {
            let fraction = self.indexed_bytes as f32 / self.size.max(1) as f32;
            ui.add(
                egui::ProgressBar::new(fraction)
                    .text(format!("줄 인덱싱 중… {:.0}%", fraction * 100.0)),
            );
        }
        if let Some(error) = &self.error {
            ui.colored_label(Color32::from_rgb(230, 100, 100), error);
        }
        let row_height = LINE_HEIGHT * zoom;
        let mut wanted = None;
        let font = FontId::monospace(12.0 * zoom);
        let output = egui::ScrollArea::both()
            .id_salt(("large-text", self.path.clone()))
            .vertical_scroll_offset(self.scroll_offset)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, self.line_count as usize, |ui, range| {
                let first = range.start as u64;
                let count = range.len().min(PAGE_LINES);
                if let Some(missing) = (0..count)
                    .map(|offset| first + offset as u64)
                    .find(|line| !self.lines.contains_key(line))
                {
                    wanted = Some((missing, count));
                }
                for row in range {
                    let line_no = row as u64;
                    let text = self.lines.get(&line_no).map(String::as_str).unwrap_or("…");
                    ui.push_id(("text-preview-row", line_no), |ui| {
                        preview_row(
                            ui,
                            row_height,
                            &font,
                            text,
                            RowNumber::Original(line_no + 1),
                        );
                    });
                }
            });
        self.scroll_offset = output.state.clamped_offset().y;
        if let Some((first, count)) = wanted {
            let request = (first, count.min(PAGE_LINES));
            if self.requested != Some(request) {
                self.requested = Some(request);
                let _ = self.tx.send(Command::Read(request.0, request.1));
            }
        }
    }
}

impl Drop for LargeTextView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn start_indexer(
    path: PathBuf,
    shared_index: Arc<Mutex<LineIndex>>,
    shared_encoding: Arc<Mutex<Option<&'static encoding_rs::Encoding>>>,
    cancel: Arc<AtomicBool>,
    events: Sender<Event>,
    repaint: egui::Context,
) {
    thread::spawn(move || {
        let encoding = match large_text::detect_encoding(&path) {
            Ok(encoding) => encoding,
            Err(error) => {
                let _ = events.send(Event::Error(error.to_string()));
                repaint.request_repaint();
                return;
            }
        };
        if let Ok(mut slot) = shared_encoding.lock() {
            *slot = Some(encoding);
        }
        let mut index = LineIndex::new(std::fs::metadata(&path).map_or(0, |m| m.len()));
        let encoding_name = encoding.name().to_string();
        if let Ok(first) = large_text::read_lines(&path, encoding, &index, 0, 1) {
            let _ = events.send(Event::Lines(first));
        }
        let _ = events.send(progress_event(&index, encoding_name.clone()));
        let result = large_text::build_index(&path, &mut index, &cancel, |progress| {
            if let Ok(mut shared) = shared_index.lock() {
                *shared = progress.clone();
            }
            let _ = events.send(progress_event(progress, encoding_name.clone()));
            repaint.request_repaint();
        });
        if let Err(error) = result {
            let _ = events.send(Event::Error(error.to_string()));
        }
        repaint.request_repaint();
    });
}

fn progress_event(index: &LineIndex, encoding: String) -> Event {
    Event::Progress {
        line_count: index.line_count,
        scanned_bytes: index.scanned_bytes,
        complete: index.complete,
        encoding,
    }
}

fn start_reader(
    path: PathBuf,
    index: Arc<Mutex<LineIndex>>,
    encoding: Arc<Mutex<Option<&'static encoding_rs::Encoding>>>,
    cancel: Arc<AtomicBool>,
    commands: Receiver<Command>,
    events: Sender<Event>,
    repaint: egui::Context,
) {
    thread::spawn(move || {
        while let Ok(command) = commands.recv() {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let Command::Read(first, count) = command;
            let Some(encoding) = encoding.lock().ok().and_then(|slot| *slot) else {
                continue;
            };
            let snapshot = match index.lock() {
                Ok(index) => index.clone(),
                Err(_) => continue,
            };
            match large_text::read_lines(
                &path,
                encoding,
                &snapshot,
                first,
                count.min(PAGE_LINES * 2),
            ) {
                Ok(lines) => {
                    let _ = events.send(Event::Lines(lines));
                    repaint.request_repaint();
                }
                Err(error) => {
                    let _ = events.send(Event::Error(error.to_string()));
                }
            }
        }
    });
}

fn start_watcher(
    path: PathBuf,
    cancel: Arc<AtomicBool>,
    events: Sender<Event>,
    repaint: egui::Context,
) {
    thread::spawn(move || {
        let initial = match std::fs::metadata(&path) {
            Ok(metadata) => (metadata.len(), metadata.modified().ok()),
            Err(error) => {
                let _ = events.send(Event::Error(error.to_string()));
                return;
            }
        };
        while !cancel.load(Ordering::Acquire) {
            thread::sleep(std::time::Duration::from_millis(500));
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let changed = std::fs::metadata(&path)
                .map(|metadata| (metadata.len(), metadata.modified().ok()) != initial)
                .unwrap_or(true);
            if changed {
                cancel.store(true, Ordering::Release);
                let _ = events.send(Event::Error(
                    "미리보기 중 파일이 변경되었습니다. 다시 열어 주세요.".into(),
                ));
                repaint.request_repaint();
                break;
            }
        }
    });
}
