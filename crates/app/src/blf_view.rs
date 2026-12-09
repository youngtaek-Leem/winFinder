use crate::preview_filter::{PreviewFilter, RowNumber, Source, preview_row};
use eframe::egui::{self, FontId, Ui};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use winfinder_preview::blf::{self, Index, Page};

const PAGE_ROWS: usize = 256;
const SEGMENT_ROWS: usize = 250_000;

enum Event {
    Rows(usize, Vec<String>),
    IndexError(String),
    ReadError(String),
}

pub struct BlfView {
    path: PathBuf,
    size: u64,
    index: Arc<Mutex<Index>>,
    tx: Sender<Page>,
    rx: Receiver<Event>,
    cancelled: Arc<AtomicBool>,
    page_first: usize,
    rows: Vec<String>,
    reading: bool,
    read_failed: bool,
    error: Option<String>,
    scroll: f32,
    segment: usize,
    filter: PreviewFilter,
}

impl BlfView {
    pub fn new(path: PathBuf, size: u64, repaint: egui::Context) -> Self {
        let index = Arc::new(Mutex::new(Index::default()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (events, rx) = channel();
        let (tx, requests) = channel::<Page>();
        {
            let path = path.clone();
            let index = index.clone();
            let cancelled = cancelled.clone();
            let events = events.clone();
            let repaint = repaint.clone();
            thread::spawn(move || {
                if let Err(err) = blf::build_index(&path, &index, &cancelled, || {
                    repaint.request_repaint();
                }) {
                    let _ = events.send(Event::IndexError(err.to_string()));
                    repaint.request_repaint();
                }
            });
        }
        {
            let path = path.clone();
            let cancelled = cancelled.clone();
            thread::spawn(move || {
                while let Ok(page) = requests.recv() {
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = match blf::read_rows(&path, page, &cancelled) {
                        Ok(rows) => Event::Rows(page.first, rows),
                        Err(err) => Event::ReadError(err.to_string()),
                    };
                    if events.send(result).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            });
        }
        Self {
            path,
            size,
            index,
            tx,
            rx,
            cancelled,
            page_first: 0,
            rows: Vec::new(),
            reading: false,
            read_failed: false,
            error: None,
            scroll: 0.0,
            segment: 0,
            filter: PreviewFilter::default(),
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Rows(first, rows) => {
                    self.page_first = first;
                    self.rows = rows;
                    self.reading = false;
                }
                Event::IndexError(error) => self.error = Some(error),
                Event::ReadError(error) => {
                    self.read_failed = true;
                    self.error = Some(error);
                }
            }
        }
        let progress = self.index.lock().unwrap().progress();
        self.filter.controls(ui);
        if self.filter.waiting_for_apply() {
            ui.label("검색어를 적용하려면 Enter 키를 누르거나 적용 버튼을 클릭하세요.");
            return;
        }
        if progress.complete {
            self.filter.start(ui.ctx(), || Source::Blf {
                path: self.path.clone(),
                index: self.index.clone(),
            });
        }
        if self.filter.active() {
            if !progress.complete
                && let Some(error) = &self.error
            {
                ui.colored_label(ui.visuals().error_fg_color, error);
                return;
            }
            self.filter.show(
                ui,
                zoom,
                self.size,
                Some(blf::ROW_HEADER.len().max(56 + progress.max_data_bytes * 3)),
            );
            return;
        }
        let row_height = 18.0 * zoom;
        let row_pitch = row_height + ui.spacing().item_spacing.y;
        let segments = progress.frames.div_ceil(SEGMENT_ROWS).max(1);
        ui.horizontal(|ui| {
            ui.label(format!("CAN 프레임 {}개", progress.frames));
            if ui
                .add_enabled(progress.frames > 0, egui::Button::new("처음"))
                .clicked()
            {
                self.segment = 0;
                self.scroll = 0.0;
            }
            if ui
                .add_enabled(progress.frames > 0, egui::Button::new("끝"))
                .clicked()
            {
                self.segment = segments - 1;
                self.scroll =
                    (progress.frames - self.segment * SEGMENT_ROWS + 1) as f32 * row_pitch;
            }
            if segments > 1 {
                // Keep the scroll area short enough for subpixel positioning even in very large logs.
                let mut segment = self.segment + 1;
                if ui
                    .add_enabled(segment > 1, egui::Button::new("이전 구간"))
                    .clicked()
                {
                    segment -= 1;
                }
                ui.add(
                    egui::DragValue::new(&mut segment)
                        .range(1..=segments)
                        .prefix("구간 ")
                        .suffix(format!(" / {segments}")),
                );
                if ui
                    .add_enabled(segment < segments, egui::Button::new("다음 구간"))
                    .clicked()
                {
                    segment += 1;
                }
                if self.segment != segment - 1 {
                    self.segment = segment - 1;
                    self.scroll = 0.0;
                }
            }
        });
        if let Some(error) = &self.error {
            ui.colored_label(
                egui::Color32::from_rgb(230, 100, 100),
                format!("BLF 파일을 읽을 수 없습니다. {error}"),
            );
        } else if !progress.complete {
            let fraction = (progress.scanned_bytes as f32 / self.size.max(1) as f32).min(0.99);
            ui.add(
                egui::ProgressBar::new(fraction)
                    .text(format!("BLF 인덱싱 중… {:.0}%", fraction * 100.0)),
            );
        }
        if progress.frames == 0 {
            return;
        }

        let font = FontId::monospace(12.0 * zoom);
        let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
        let columns = blf::ROW_HEADER.len().max(56 + progress.max_data_bytes * 3);
        let row_width = columns as f32 * char_width;
        let segment_first = self.segment * SEGMENT_ROWS;
        let segment_rows = (progress.frames - segment_first).min(SEGMENT_ROWS);
        let mut wanted = None;
        let output = egui::ScrollArea::both()
            .id_salt(("can-log", &self.path))
            .vertical_scroll_offset(self.scroll)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, segment_rows + 1, |ui, range| {
                ui.set_min_width(row_width);
                for row in range {
                    let text = if row == 0 {
                        blf::ROW_HEADER
                    } else {
                        let frame = segment_first + row - 1;
                        let loaded = frame
                            .checked_sub(self.page_first)
                            .and_then(|offset| self.rows.get(offset));
                        if loaded.is_none() && wanted.is_none() {
                            wanted = Some(frame);
                        }
                        loaded.map_or("…", String::as_str)
                    };
                    let id = if row == 0 {
                        None
                    } else {
                        Some(segment_first + row - 1)
                    };
                    ui.push_id(("can-log-row", id), |ui| {
                        preview_row(ui, row_height, &font, text, RowNumber::Hidden);
                    });
                }
            });
        self.scroll = output.state.clamped_offset().y;
        if !self.reading
            && !self.read_failed
            && let Some(frame) = wanted
            && let Some(page) = self
                .index
                .lock()
                .unwrap()
                .page(frame / PAGE_ROWS * PAGE_ROWS, PAGE_ROWS * 2)
        {
            self.reading = self.tx.send(page).is_ok();
        }
    }
}

impl Drop for BlfView {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
