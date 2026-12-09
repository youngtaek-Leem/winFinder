use eframe::egui::{self, Color32, FontId, RichText, TextEdit, Ui};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

const ROW_BYTES: u64 = 16;
const PAGE_ROWS: usize = 512;
const BASE_ROW_HEIGHT: f32 = 20.0;
const BASE_ROW_WIDTH: f32 = 680.0;

enum Command {
    Read(u64, usize),
}

enum Event {
    Rows(Vec<(u64, String)>),
    Error(String),
}

pub struct LargeHexView {
    path: PathBuf,
    size: u64,
    tx: Sender<Command>,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    rows: BTreeMap<u64, String>,
    requested: Option<(u64, usize)>,
    offset_input: String,
    scroll_offset: f32,
    scroll_target: Option<u64>,
    error: Option<String>,
}

impl LargeHexView {
    pub fn new(path: PathBuf, size: u64, repaint: egui::Context) -> Self {
        let (tx, commands) = channel();
        let (events, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        start_reader(
            path.clone(),
            size,
            commands,
            events,
            cancel.clone(),
            repaint,
        );
        Self {
            path,
            size,
            tx,
            rx,
            cancel,
            rows: BTreeMap::new(),
            requested: None,
            offset_input: String::new(),
            scroll_offset: 0.0,
            scroll_target: None,
            error: None,
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32) {
        self.poll();
        ui.horizontal(|ui| {
            ui.label("오프셋 (HEX)");
            let response = ui.add(
                TextEdit::singleline(&mut self.offset_input)
                    .desired_width(120.0)
                    .hint_text("예: 01A2B3C0"),
            );
            let go = ui.button("이동").clicked()
                || (response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)));
            if go {
                let value = self
                    .offset_input
                    .trim()
                    .trim_start_matches("0x")
                    .trim_start_matches("0X");
                if let Ok(offset) = u64::from_str_radix(value, 16) {
                    if offset < self.size {
                        self.scroll_target = Some(offset / ROW_BYTES);
                        self.error = None;
                    } else {
                        self.error = Some("오프셋이 파일 크기를 벗어났습니다.".into());
                    }
                } else {
                    self.error = Some("오프셋을 16진수로 입력해 주세요.".into());
                }
            }
            ui.label(
                RichText::new(format!("{} bytes · {}행", self.size, self.row_count()))
                    .color(Color32::GRAY)
                    .size(10.0),
            );
        });
        if let Some(error) = &self.error {
            ui.colored_label(Color32::from_rgb(230, 100, 100), error);
        }
        let row_height = BASE_ROW_HEIGHT * zoom;
        if let Some(target) = self.scroll_target.take() {
            self.scroll_offset = target as f32 * row_height;
        }
        let mut wanted = None;
        let output = egui::ScrollArea::both()
            .id_salt(("large-hex", self.path.clone()))
            .vertical_scroll_offset(self.scroll_offset)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, self.row_count(), |ui, range| {
                let first = range.start as u64;
                let count = range.len().min(PAGE_ROWS);
                if let Some(missing) = (0..count)
                    .map(|offset| first + offset as u64)
                    .find(|row| !self.rows.contains_key(row))
                {
                    wanted = Some((missing, count));
                }
                for row in range {
                    let text = self
                        .rows
                        .get(&(row as u64))
                        .map(String::as_str)
                        .unwrap_or("…");
                    ui.add_sized(
                        [BASE_ROW_WIDTH * zoom, row_height],
                        egui::Label::new(RichText::new(text).font(FontId::monospace(12.0 * zoom)))
                            .wrap_mode(egui::TextWrapMode::Extend)
                            .selectable(true),
                    );
                }
            });
        self.scroll_offset = output.state.clamped_offset().y;
        if let Some((first, count)) = wanted {
            let request = (first, count.min(PAGE_ROWS));
            if self.requested != Some(request) {
                self.requested = Some(request);
                let _ = self.tx.send(Command::Read(request.0, request.1));
            }
        }
    }

    fn poll(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Rows(rows) => {
                    for (row, text) in rows {
                        self.rows.insert(row, text);
                    }
                    while self.rows.len() > PAGE_ROWS * 3 {
                        if let Some(first) = self.rows.keys().next().copied() {
                            self.rows.remove(&first);
                        }
                    }
                    self.requested = None;
                }
                Event::Error(error) => self.error = Some(error),
            }
        }
    }

    fn row_count(&self) -> usize {
        self.size.div_ceil(ROW_BYTES).min(usize::MAX as u64) as usize
    }
}

impl Drop for LargeHexView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn start_reader(
    path: PathBuf,
    size: u64,
    commands: Receiver<Command>,
    events: Sender<Event>,
    cancel: Arc<AtomicBool>,
    repaint: egui::Context,
) {
    thread::spawn(move || {
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) => {
                let _ = events.send(Event::Error(error.to_string()));
                return;
            }
        };
        while let Ok(Command::Read(first_row, count)) = commands.recv() {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let offset = first_row.saturating_mul(ROW_BYTES);
            if let Err(error) = file.seek(SeekFrom::Start(offset)) {
                let _ = events.send(Event::Error(error.to_string()));
                repaint.request_repaint();
                continue;
            }
            let bytes_to_read = (count as u64)
                .saturating_mul(ROW_BYTES)
                .min(size.saturating_sub(offset)) as usize;
            let mut bytes = vec![0; bytes_to_read];
            if let Err(error) = file.read_exact(&mut bytes) {
                let _ = events.send(Event::Error(error.to_string()));
                repaint.request_repaint();
                continue;
            }
            let text_rows = winfinder_preview::format_hex_rows(offset, &bytes);
            let rows = text_rows
                .into_iter()
                .enumerate()
                .map(|(index, text)| (first_row + index as u64, text))
                .collect();
            let _ = events.send(Event::Rows(rows));
            repaint.request_repaint();
        }
    });
}
