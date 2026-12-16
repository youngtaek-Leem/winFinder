use crate::preview_find::{FindBar, Task};
use eframe::egui::{self, Color32, FontId, RichText, TextEdit, Ui};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

const ROW_BYTES: u64 = 16;
const PAGE_ROWS: usize = 512;
const SEGMENT_ROWS: u64 = 250_000;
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
    segment: u64,
    error: Option<String>,
    read_failed: bool,
    find: FindBar,
    ascii: bool,
    task: Option<Task<winfinder_preview::filter::Results>>,
    hits: Option<winfinder_preview::filter::Results>,
    pattern_len: u64,
    find_error: Option<String>,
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
            segment: 0,
            error: None,
            read_failed: false,
            find: FindBar::default(),
            ascii: false,
            task: None,
            hits: None,
            pattern_len: 0,
            find_error: None,
        }
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32, find: bool) {
        self.poll();
        if find {
            self.find.open();
        }
        if self.find.open {
            self.show_find(ui);
        }
        let segments = self.row_count().div_ceil(SEGMENT_ROWS).max(1);
        ui.horizontal_wrapped(|ui| {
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
            if segments > 1 {
                let mut segment = self.segment + 1;
                ui.add(
                    egui::DragValue::new(&mut segment)
                        .range(1..=segments)
                        .prefix("구간 ")
                        .suffix(format!(" / {segments}")),
                );
                if segment != self.segment + 1 {
                    self.scroll_target = Some((segment - 1) * SEGMENT_ROWS);
                }
            }
        });
        if let Some(error) = &self.error {
            ui.colored_label(Color32::from_rgb(230, 100, 100), error);
        }
        let row_height = BASE_ROW_HEIGHT * zoom;
        if let Some(target) = self.scroll_target.take() {
            self.segment = target / SEGMENT_ROWS;
            self.scroll_offset =
                (target % SEGMENT_ROWS) as f32 * (row_height + ui.spacing().item_spacing.y);
        }
        let first_row = self.segment * SEGMENT_ROWS;
        let rows = (self.row_count() - first_row).min(SEGMENT_ROWS) as usize;
        let highlight = self
            .match_offset()
            .map(|start| start..start + self.pattern_len);
        let font = FontId::monospace(12.0 * zoom);
        let mut wanted = None;
        let output = egui::ScrollArea::both()
            .id_salt(("large-hex", self.path.clone()))
            .vertical_scroll_offset(self.scroll_offset)
            .auto_shrink([false, false])
            .show_rows(ui, row_height, rows, |ui, range| {
                ui.set_min_width(BASE_ROW_WIDTH * zoom);
                for row in range.map(|row| first_row + row as u64) {
                    let offset = row * ROW_BYTES;
                    let text = self.rows.get(&row);
                    if text.is_none() && wanted.is_none() {
                        wanted = Some(row / PAGE_ROWS as u64 * PAGE_ROWS as u64);
                    }
                    let content = text.map_or_else(
                        || RichText::new("…").font(font.clone()).into(),
                        |text| hex_label(ui, text, &font, offset, self.size, highlight.as_ref()),
                    );
                    ui.push_id(row, |ui| {
                        ui.set_min_width(BASE_ROW_WIDTH * zoom);
                        ui.add_sized(
                            [BASE_ROW_WIDTH * zoom, row_height],
                            egui::Label::new(content).extend().selectable(true),
                        );
                    });
                }
            });
        self.scroll_offset = output.state.clamped_offset().y;
        if let Some(first) = wanted
            && self.requested.is_none()
            && !self.read_failed
        {
            let request = (first, PAGE_ROWS * 2);
            if self.tx.send(Command::Read(request.0, request.1)).is_ok() {
                self.requested = Some(request);
            } else {
                self.read_failed = true;
                self.error = Some("HEX 미리보기 읽기가 중단되었습니다.".into());
            }
        }
    }

    fn show_find(&mut self, ui: &mut Ui) {
        if let Some(result) = self.task.as_mut().and_then(Task::poll) {
            self.task = None;
            match result {
                Ok(hits) => {
                    self.hits = Some(hits);
                    self.scroll_target = self.match_offset().map(|offset| offset / ROW_BYTES);
                }
                Err(error) => self.find_error = Some(error),
            }
        }
        let ascii = self.ascii;
        let count = self.hits.as_ref().map_or(0, |hits| hits.count);
        let (query, close) = ui
            .horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.ascii, false, "HEX");
                ui.selectable_value(&mut self.ascii, true, "ASCII");
                let hint = if self.ascii {
                    "예: ERROR"
                } else {
                    "예: 4D 5A"
                };
                let query = self.find.query(ui, hint);
                if self.find.navigate(ui, count) {
                    self.scroll_target = self.match_offset().map(|offset| offset / ROW_BYTES);
                }
                (query, ui.button("닫기").clicked())
            })
            .inner;
        if close || ascii != self.ascii {
            self.scroll_target = None;
            self.task = None;
            self.hits = None;
            self.find_error = None;
            self.find.current = 0;
        }
        if close {
            self.find = FindBar::default();
            return;
        }
        if let Some(query) = query {
            self.task = None;
            self.hits = None;
            self.find_error = None;
            self.find.current = 0;
            let pattern = if self.ascii {
                if !query.is_empty() && query.is_ascii() {
                    Ok(query.into_bytes())
                } else {
                    Err("검색할 ASCII 문자를 입력하세요.")
                }
            } else {
                winfinder_preview::hex::parse_pattern(&query)
            };
            match pattern {
                Ok(pattern) => {
                    let path = self.path.clone();
                    let size = self.size;
                    self.pattern_len = pattern.len() as u64;
                    self.task = Some(Task::start(ui.ctx(), move |cancel, progress| {
                        let scan = || -> std::io::Result<_> {
                            let mut file = std::fs::File::open(path)?;
                            let stamp = file.metadata()?;
                            let changed = || {
                                std::io::Error::other(
                                    "파일이 변경되었습니다. 미리보기를 다시 열어 주세요.",
                                )
                            };
                            if stamp.len() != size {
                                return Err(changed());
                            }
                            let hits = winfinder_preview::hex::find(
                                (&mut file).take(size),
                                0,
                                &pattern,
                                cancel,
                                |done| progress(done, size),
                            )?;
                            let latest = file.metadata()?;
                            if latest.len() != size
                                || latest.modified().ok() != stamp.modified().ok()
                            {
                                return Err(changed());
                            }
                            Ok(hits)
                        };
                        scan().map_err(|error| error.to_string())
                    }));
                }
                Err(error) => self.find_error = Some(error.into()),
            }
        }
        if let Some(task) = &self.task {
            task.status(ui);
        } else if let Some(error) = &self.find_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if let Some(offset) = self.match_offset() {
            ui.label(format!("일치 오프셋 0x{offset:X}"));
        } else if self.hits.is_some() {
            ui.label("일치하는 바이트열이 없습니다.");
        }
    }

    fn match_offset(&self) -> Option<u64> {
        self.hits
            .as_ref()?
            .page(self.find.current, 1)
            .first()
            .map(|offset| *offset as u64)
    }

    fn poll(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Rows(rows) => {
                    if let Some((first, _)) = rows.first() {
                        self.rows
                            .retain(|row, _| row.abs_diff(*first) <= (PAGE_ROWS * 2) as u64);
                    }
                    for (row, text) in rows {
                        self.rows.insert(row, text);
                    }
                    self.requested = None;
                }
                Event::Error(error) => {
                    self.error = Some(error);
                    self.read_failed = true;
                    self.requested = None;
                }
            }
        }
    }

    fn row_count(&self) -> u64 {
        self.size.div_ceil(ROW_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_both_columns_when_match_crosses_a_row_at_a_large_offset() {
        let ctx = egui::Context::default();
        let start = 1_u64 << 32;
        let rows = winfinder_preview::format_hex_rows(start, b"abcdefghijklmnopqrs");
        let hit = start + 15..start + 18;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for (index, expected) in [["70", "p"], ["71 72", "qr"]].iter().enumerate() {
                let label = hex_label(
                    ui,
                    &rows[index],
                    &FontId::monospace(12.0),
                    start + index as u64 * ROW_BYTES,
                    start + 19,
                    Some(&hit),
                );
                let egui::WidgetText::LayoutJob(job) = label else {
                    panic!("expected highlighted byte ranges");
                };
                let marked: Vec<_> = job
                    .sections
                    .iter()
                    .filter(|section| section.format.background != Color32::TRANSPARENT)
                    .map(|section| &job.text[section.byte_range.start.0..section.byte_range.end.0])
                    .collect();
                assert_eq!(&marked[..], expected);
            }
        })
        .drop_without_applying_deltas();
    }
}

fn hex_label(
    ui: &Ui,
    text: &str,
    font: &FontId,
    offset: u64,
    size: u64,
    highlight: Option<&Range<u64>>,
) -> egui::WidgetText {
    use egui::text::{LayoutJob, TextFormat};
    let count = (size - offset).min(ROW_BYTES) as usize;
    let Some(hit) = highlight.filter(|hit| hit.start < offset + count as u64 && hit.end > offset)
    else {
        return RichText::new(text).font(font.clone()).into();
    };
    let first = hit.start.saturating_sub(offset) as usize;
    let end = (hit.end - offset).min(count as u64) as usize;
    let hex = text.find("  ").unwrap() + 2;
    let start_hex = hex + first * 3 + usize::from(first >= 8);
    let last_hex = hex + (end - 1) * 3 + usize::from(end > 8) + 2;
    let ascii = text.len() - count;
    let plain = TextFormat::simple(font.clone(), Color32::PLACEHOLDER);
    let marked = TextFormat {
        background: ui.visuals().selection.bg_fill,
        ..plain.clone()
    };
    let mut job = LayoutJob::default();
    job.append(&text[..start_hex], 0.0, plain.clone());
    job.append(&text[start_hex..last_hex], 0.0, marked.clone());
    job.append(&text[last_hex..ascii + first], 0.0, plain.clone());
    job.append(&text[ascii + first..ascii + end], 0.0, marked);
    job.append(&text[ascii + end..], 0.0, plain);
    job.into()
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
