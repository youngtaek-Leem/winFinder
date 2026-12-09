use crate::preview_filter::{PreviewFilter, RowNumber, Source, preview_row, preview_row_job};
use crate::text_search::{
    self, FIND_RESULT_LIMIT, FindStatus, SearchAction, SearchMode,
};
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
    SearchProgress(u64, u64),
    SearchResult(Vec<(u64, u64)>),
    Error(String),
}

pub struct LargeTextView {
    path: PathBuf,
    size: u64,
    encoding: Arc<Mutex<Option<&'static encoding_rs::Encoding>>>,
    tx: Sender<Command>,
    event_sender: Sender<Event>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    search_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    lines: BTreeMap<u64, String>,
    requested: Option<(u64, usize)>,
    encoding_name: String,
    line_count: u64,
    indexed_bytes: u64,
    complete: bool,
    error: Option<String>,
    mode: SearchMode,
    find_query: String,
    find_case_sensitive: bool,
    find_searched: bool,
    find_capped: bool,
    find_focus: bool,
    matches: Vec<(u64, u64)>,
    search_progress: Option<(u64, u64)>,
    scroll_offset: f32,
    scroll_target: Option<u64>,
    index: Arc<Mutex<LineIndex>>,
    filter: PreviewFilter,
}

impl LargeTextView {
    pub fn new(path: PathBuf, size: u64, repaint: egui::Context) -> Self {
        let index = Arc::new(Mutex::new(LineIndex::new(size)));
        let encoding = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let search_cancel = Arc::new(Mutex::new(None));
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
        start_watcher(
            path.clone(),
            cancel.clone(),
            search_cancel.clone(),
            event_tx.clone(),
            repaint.clone(),
        );
        Self {
            path,
            size,
            encoding,
            tx,
            event_sender: event_tx,
            rx,
            cancel,
            search_cancel,
            lines: BTreeMap::new(),
            requested: None,
            encoding_name: "감지 중".into(),
            line_count: 1,
            indexed_bytes: 0,
            complete: false,
            error: None,
            mode: SearchMode::Filter,
            find_query: String::new(),
            find_case_sensitive: false,
            find_searched: false,
            find_capped: false,
            find_focus: false,
            matches: Vec::new(),
            search_progress: None,
            scroll_offset: 0.0,
            scroll_target: None,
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
                Event::SearchProgress(done, total) => self.search_progress = Some((done, total)),
                Event::SearchResult(matches) => {
                    self.find_capped = matches.len() >= FIND_RESULT_LIMIT;
                    self.matches = matches;
                    self.search_progress = None;
                    if let Some((line, _)) = self.matches.first() {
                        self.scroll_target = Some(*line);
                    }
                }
                Event::Error(error) => self.error = Some(error),
            }
        }
        if self.complete {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32, ctx: &egui::Context) {
        self.poll(ctx);
        let row_height = LINE_HEIGHT * zoom;
        let request_focus = std::mem::take(&mut self.find_focus);
        let stale = self.find_searched
            && (self.filter.query() != self.find_query
                || self.filter.case_sensitive() != self.find_case_sensitive);
        let action = text_search::search_toolbar(
            ui,
            &mut self.filter,
            &mut self.mode,
            FindStatus {
                searched: self.find_searched,
                count: self.matches.len(),
                capped: self.find_capped,
                busy: self.search_progress.is_some(),
                progress: self.search_progress,
                stale,
                enabled: self.complete,
            },
            request_focus,
        );
        self.handle_search_action(action, row_height);
        if self.mode == SearchMode::Filter {
            if self.cancel.load(Ordering::Relaxed) || (!self.complete && self.error.is_some()) {
                self.filter.cancel();
            } else if self.filter.active() {
                self.cancel_search();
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
        if self
            .scroll_target
            .is_some_and(|target| target < self.line_count)
        {
            self.scroll_offset = self.scroll_target.take().unwrap() as f32 * row_height;
        }
        let find_active = self.mode == SearchMode::Find && !self.find_query.is_empty();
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
                        if find_active {
                            let ranges = text_search::find_ranges(
                                text,
                                &self.find_query,
                                self.find_case_sensitive,
                            );
                            let job =
                                text_search::highlighted_job(ui, text, &ranges, font.clone());
                            preview_row_job(
                                ui,
                                row_height,
                                &font,
                                job,
                                RowNumber::Original(line_no + 1),
                            );
                        } else {
                            preview_row(
                                ui,
                                row_height,
                                &font,
                                text,
                                RowNumber::Original(line_no + 1),
                            );
                        }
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

    pub fn request_find(&mut self) {
        self.filter.deactivate();
        self.mode = SearchMode::Find;
        self.find_focus = true;
    }

    fn handle_search_action(&mut self, action: SearchAction, row_height: f32) {
        match action {
            SearchAction::None => {}
            SearchAction::Toggle => match self.mode {
                SearchMode::Find => self.filter.deactivate(),
                SearchMode::Filter => self.cancel_search(),
            },
            SearchAction::ApplyFilter => {
                self.mode = SearchMode::Filter;
                self.filter.apply();
            }
            SearchAction::Find => self.start_search(),
            SearchAction::Clear => {
                if self.mode == SearchMode::Find {
                    self.cancel_search();
                    self.filter.clear_query();
                    self.matches.clear();
                    self.find_query.clear();
                    self.find_searched = false;
                    self.find_capped = false;
                } else {
                    self.filter.clear_query();
                }
            }
            SearchAction::Previous => self.move_match(false, row_height),
            SearchAction::Next => self.move_match(true, row_height),
        }
    }

    fn cancel_search(&mut self) {
        if let Ok(mut current) = self.search_cancel.lock()
            && let Some(cancel) = current.take()
        {
            cancel.store(true, Ordering::Release);
        }
        self.search_progress = None;
    }

    fn start_search(&mut self) {
        let query = self.filter.query().to_owned();
        if query.is_empty() {
            return;
        }
        self.mode = SearchMode::Find;
        self.find_query.clone_from(&query);
        self.find_case_sensitive = self.filter.case_sensitive();
        self.find_searched = true;
        self.find_capped = false;
        if let Ok(mut current) = self.search_cancel.lock() {
            if let Some(cancel) = current.take() {
                cancel.store(true, Ordering::Release);
            }
            let cancel = Arc::new(AtomicBool::new(false));
            *current = Some(cancel.clone());
            self.matches.clear();
            self.search_progress = Some((0, self.size));
            let path = self.path.clone();
            let case_sensitive = self.find_case_sensitive;
            let encoding = self.encoding.clone();
            let event_tx = self.tx_events();
            thread::spawn(move || {
                let Some(encoding) = encoding.lock().ok().and_then(|guard| *guard) else {
                    return;
                };
                let result = large_text::search_file(
                    &path,
                    encoding,
                    &query,
                    case_sensitive,
                    &cancel,
                    |done, total| {
                        let _ = event_tx.send(Event::SearchProgress(done, total));
                    },
                );
                match result {
                    Ok(matches) if !cancel.load(Ordering::Acquire) => {
                        let _ = event_tx.send(Event::SearchResult(matches));
                    }
                    Err(error) => {
                        let _ = event_tx.send(Event::Error(error.to_string()));
                    }
                    _ => {}
                }
            });
        }
    }

    fn tx_events(&self) -> Sender<Event> {
        self.event_sender.clone()
    }

    fn move_match(&mut self, next: bool, row_height: f32) {
        if self.matches.is_empty() {
            return;
        }
        let current_line = (self.scroll_offset / row_height.max(1.0)).max(0.0) as u64;
        let target = if next {
            self.matches
                .iter()
                .position(|(line, _)| *line > current_line)
                .unwrap_or(0)
        } else {
            self.matches
                .iter()
                .rposition(|(line, _)| *line < current_line)
                .unwrap_or(self.matches.len() - 1)
        };
        self.scroll_target = Some(self.matches[target].0);
    }
}

impl Drop for LargeTextView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Ok(mut current) = self.search_cancel.lock()
            && let Some(cancel) = current.take()
        {
            cancel.store(true, Ordering::Release);
        }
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
    search_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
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
                if let Ok(current) = search_cancel.lock()
                    && let Some(search) = current.as_ref()
                {
                    search.store(true, Ordering::Release);
                }
                let _ = events.send(Event::Error(
                    "미리보기 중 파일이 변경되었습니다. 다시 열어 주세요.".into(),
                ));
                repaint.request_repaint();
                break;
            }
        }
    });
}
