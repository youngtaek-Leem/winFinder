use eframe::egui::{self, FontId, RichText, Ui};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use winfinder_preview::filter::{self, Matcher, Results, Scan};
use winfinder_preview::{blf, large_text};

const PAGE_ROWS: usize = 64;
const SEGMENT_ROWS: usize = 250_000;
type Row = (usize, String);
type PageResult = io::Result<(usize, Vec<Row>)>;

pub(crate) enum RowNumber {
    Hidden,
    Pending,
    Original(u64),
}

pub(crate) fn preview_row(
    ui: &mut Ui,
    row_height: f32,
    font: &FontId,
    text: &str,
    number: RowNumber,
) -> egui::Response {
    preview_row_widget(
        ui,
        row_height,
        font,
        RichText::new(text).font(font.clone()),
        number,
    )
}

pub(crate) fn preview_row_job(
    ui: &mut Ui,
    row_height: f32,
    font: &FontId,
    job: egui::text::LayoutJob,
    number: RowNumber,
) -> egui::Response {
    preview_row_widget(ui, row_height, font, job, number)
}

fn preview_row_widget(
    ui: &mut Ui,
    row_height: f32,
    font: &FontId,
    text: impl Into<egui::WidgetText>,
    number: RowNumber,
) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(0.0, row_height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            if !matches!(number, RowNumber::Hidden) {
                let label = match number {
                    RowNumber::Original(number) => number.to_string(),
                    _ => String::new(),
                };
                ui.add_sized(
                    [64.0, row_height],
                    egui::Label::new(
                        RichText::new(label)
                            .monospace()
                            .size(font.size * (10.0 / 12.0))
                            .weak(),
                    )
                    .truncate()
                    .selectable(false),
                );
            }
            ui.add(
                egui::Label::new(text)
                    .halign(egui::Align::LEFT)
                    .extend()
                    .selectable(true),
            )
        },
    )
    .inner
}

#[derive(Clone)]
pub enum Source {
    Small(Arc<str>),
    Text {
        path: PathBuf,
        encoding: &'static encoding_rs::Encoding,
        index: Arc<Mutex<large_text::LineIndex>>,
    },
    Blf {
        path: PathBuf,
        index: Arc<Mutex<blf::Index>>,
    },
}

impl Source {
    fn scan(&self, terms: &[String], case_sensitive: bool, scan: &mut Scan<'_>) -> io::Result<()> {
        match self {
            Self::Small(text) => {
                let matcher = Matcher::new(terms, case_sensitive)?;
                let mut scratch = String::new();
                let mut scanned = 0;
                for (row, line) in filter::text_lines(text).enumerate() {
                    if scan.cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    scanned = (scanned + line.len() + 1).min(text.len());
                    scan.record(
                        scanned as u64,
                        matcher.matches(line, &mut scratch).then_some(row),
                    );
                }
                Ok(())
            }
            Self::Text { path, encoding, .. } => large_text::filter_lines(
                path,
                encoding,
                &Matcher::new(terms, case_sensitive)?,
                scan,
            ),
            Self::Blf { path, index } => blf::filter_rows(path, index, terms, case_sensitive, scan),
        }
    }

    fn read(&self, rows: &[usize], cancelled: &AtomicBool) -> io::Result<Vec<Row>> {
        match self {
            Self::Small(text) => {
                let mut wanted = rows.iter().copied().peekable();
                let mut output = Vec::with_capacity(rows.len());
                for (row, line) in filter::text_lines(text).enumerate() {
                    let Some(&next) = wanted.peek() else {
                        break;
                    };
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    if row == next {
                        output.push((row, line.to_owned()));
                        wanted.next();
                    }
                }
                Ok(output)
            }
            Self::Text {
                path,
                encoding,
                index,
            } => Ok(
                large_text::read_filtered_lines(path, encoding, index, rows, cancelled)?
                    .into_iter()
                    .map(|(row, text)| (row as usize, text))
                    .collect(),
            ),
            Self::Blf { path, index } => Ok(rows
                .iter()
                .copied()
                .zip(blf::read_filtered_rows(path, index, rows, cancelled)?)
                .collect()),
        }
    }
}

struct Job {
    source: Source,
    results: Arc<Mutex<Results>>,
    cancelled: Arc<AtomicBool>,
    request: Option<Receiver<PageResult>>,
    first: usize,
    rows: Vec<Row>,
    read_error: Option<String>,
    scroll: f32,
    segment: usize,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct PreviewFilter {
    input: String,
    case_sensitive: bool,
    applied_input: String,
    applied_case_sensitive: bool,
    validation_error: Option<&'static str>,
    pending: Option<(Vec<String>, bool)>,
    job: Option<Job>,
    worker_gate: Arc<Mutex<()>>,
}

impl PreviewFilter {
    pub fn controls(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("문자열 필터");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .desired_width(210.0)
                    .hint_text("예: ERROR, timeout"),
            );
            let enter =
                response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            ui.checkbox(&mut self.case_sensitive, "대소문자 구분");
            if ui.button("적용").clicked() || enter {
                self.apply();
            }
            if ui.button("초기화").clicked() {
                self.reset();
            }
        });
        if let Some(error) = self.validation_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    pub fn query(&self) -> &str {
        &self.input
    }

    pub fn query_mut(&mut self) -> &mut String {
        &mut self.input
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    pub fn case_sensitive_mut(&mut self) -> &mut bool {
        &mut self.case_sensitive
    }

    pub fn validation_error(&self) -> Option<&'static str> {
        self.validation_error
    }

    pub(crate) fn apply(&mut self) {
        match filter::terms(&self.input) {
            Ok(terms) => {
                self.validation_error = None;
                self.job = None;
                self.applied_input.clone_from(&self.input);
                self.applied_case_sensitive = self.case_sensitive;
                self.pending = (!terms.is_empty()).then_some((terms, self.case_sensitive));
            }
            Err(error) => self.validation_error = Some(error),
        }
    }

    fn reset(&mut self) {
        self.input.clear();
        self.applied_input.clear();
        self.validation_error = None;
        self.cancel();
    }

    pub fn clear_query(&mut self) {
        self.reset();
    }

    pub fn deactivate(&mut self) {
        self.pending = None;
        self.job = None;
        self.applied_input.clear();
        self.applied_case_sensitive = false;
        self.validation_error = None;
    }

    pub fn active(&self) -> bool {
        self.pending.is_some() || self.job.is_some()
    }

    pub fn waiting_for_apply(&self) -> bool {
        if self.input.trim().is_empty() && self.applied_input.trim().is_empty() {
            return false;
        }
        self.input.trim() != self.applied_input.trim()
            || self.case_sensitive != self.applied_case_sensitive
    }

    pub fn cancel(&mut self) {
        self.pending = None;
        self.job = None;
    }

    pub fn start(&mut self, ctx: &egui::Context, source: impl FnOnce() -> Source) {
        let Some((terms, case_sensitive)) = self.pending.take() else {
            return;
        };
        let source = source();
        let results = Arc::new(Mutex::new(Results::default()));
        let cancelled = Arc::new(AtomicBool::new(false));
        let gate = self.worker_gate.clone();
        let mut notify = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let scan_source = source.clone();
        let scan_results = results.clone();
        let scan_cancelled = cancelled.clone();
        thread::spawn(move || {
            let _current = gate.lock().unwrap();
            if scan_cancelled.load(Ordering::Relaxed) {
                return;
            }
            let mut scan = Scan::new(&scan_results, &scan_cancelled, &mut notify);
            let result = scan_source.scan(&terms, case_sensitive, &mut scan);
            scan.finish(result);
        });
        self.job = Some(Job {
            source,
            results,
            cancelled,
            request: None,
            first: 0,
            rows: Vec::new(),
            read_error: None,
            scroll: 0.0,
            segment: 0,
        });
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32, size: u64, blf_width: Option<usize>) {
        let Some(job) = &mut self.job else {
            ui.label("원본 인덱싱이 끝나면 필터를 적용합니다.");
            return;
        };
        if let Some(request) = &job.request {
            match request.try_recv() {
                Ok(Ok((first, rows))) => {
                    job.first = first;
                    job.rows = rows;
                    job.request = None;
                }
                Ok(Err(error)) => {
                    job.read_error = Some(error.to_string());
                    job.request = None;
                }
                Err(TryRecvError::Disconnected) => {
                    job.read_error = Some("필터 결과 읽기가 중단되었습니다.".into());
                    job.request = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        let (count, scanned, complete, error) = {
            let results = job.results.lock().unwrap();
            (
                results.count,
                results.scanned,
                results.complete,
                results.error.clone(),
            )
        };
        let font = FontId::monospace(12.0 * zoom);
        let row_height = 18.0 * zoom;
        let pitch = row_height + ui.spacing().item_spacing.y;
        let segments = count.div_ceil(SEGMENT_ROWS).max(1);
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("일치 {count}개"));
            if ui
                .add_enabled(count > 0, egui::Button::new("처음"))
                .clicked()
            {
                job.segment = 0;
                job.scroll = 0.0;
            }
            if ui.add_enabled(count > 0, egui::Button::new("끝")).clicked() {
                job.segment = segments - 1;
                job.scroll = (count - job.segment * SEGMENT_ROWS) as f32 * pitch;
            }
            if segments > 1 {
                let mut segment = job.segment + 1;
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
                if job.segment != segment - 1 {
                    job.segment = segment - 1;
                    job.scroll = 0.0;
                }
            }
        });
        if let Some(error) = error.as_ref().or(job.read_error.as_ref()) {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if !complete {
            let progress = (scanned as f32 / size.max(1) as f32).min(0.99);
            ui.add(
                egui::ProgressBar::new(progress)
                    .text(format!("필터 적용 중… {:.0}%", progress * 100.0)),
            );
        } else if count == 0 {
            ui.label("일치하는 줄이 없습니다.");
        }
        if count == 0 {
            return;
        }

        let segment_first = job.segment * SEGMENT_ROWS;
        let row_count = (count - segment_first).min(SEGMENT_ROWS);
        let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
        let numbered = matches!(job.source, Source::Text { .. });
        let mut wanted = None;
        let output = egui::ScrollArea::horizontal()
            .id_salt("filtered-horizontal")
            .show(ui, |ui| {
                if let Some(width) = blf_width {
                    ui.set_min_width(width as f32 * char_width);
                    preview_row(ui, row_height, &font, blf::ROW_HEADER, RowNumber::Hidden);
                }
                egui::ScrollArea::vertical()
                    .id_salt("filtered-vertical")
                    .vertical_scroll_offset(job.scroll)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, row_count, |ui, range| {
                        let page = (
                            segment_first + range.start,
                            (range.len() + 32).max(PAGE_ROWS),
                        );
                        for row in range {
                            let rank = segment_first + row;
                            let cached = rank
                                .checked_sub(job.first)
                                .and_then(|offset| job.rows.get(offset));
                            if cached.is_none() {
                                wanted = Some(page);
                            }
                            let number = if numbered {
                                cached.map_or(RowNumber::Pending, |(row, _)| {
                                    RowNumber::Original(*row as u64 + 1)
                                })
                            } else {
                                RowNumber::Hidden
                            };
                            let text = cached.map_or("…", |(_, text)| text.as_str());
                            ui.push_id(("filter-row", rank), |ui| {
                                preview_row(ui, row_height, &font, text, number);
                            });
                        }
                    })
                    .state
                    .clamped_offset()
                    .y
            });
        job.scroll = output.inner;
        if let Some((first, count)) = wanted
            && job.request.is_none()
            && job.read_error.is_none()
        {
            let rows = job.results.lock().unwrap().page(first, count);
            let (tx, rx) = channel();
            let source = job.source.clone();
            let cancelled = job.cancelled.clone();
            let ctx = ui.ctx().clone();
            job.request = Some(rx);
            thread::spawn(move || {
                let result = source.read(&rows, &cancelled).and_then(|loaded| {
                    if loaded.len() != rows.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "필터 결과를 읽을 수 없습니다.",
                        ));
                    }
                    Ok((first, loaded))
                });
                if tx.send(result).is_ok() {
                    ctx.request_repaint();
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn log_and_text_rows_keep_their_left_edge_as_widths_and_line_numbers_change() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let font = FontId::monospace(12.0);
                let left = ui.cursor().left();
                ui.set_min_width(600.0);
                let header = preview_row(ui, 18.0, &font, blf::ROW_HEADER, RowNumber::Hidden);
                let short = preview_row(ui, 18.0, &font, "short", RowNumber::Hidden);
                let long = preview_row(
                    ui,
                    18.0,
                    &font,
                    &"unwrapped ".repeat(120),
                    RowNumber::Hidden,
                );
                assert_eq!(header.rect.left(), left);
                assert_eq!(short.rect.left(), left);
                assert_eq!(long.rect.left(), left);
                assert!(long.rect.width() > 600.0);
                let pending = preview_row(ui, 18.0, &font, "…", RowNumber::Pending);
                let first = preview_row(ui, 18.0, &font, "first", RowNumber::Original(1));
                let last = preview_row(ui, 18.0, &font, "last", RowNumber::Original(115_257_623));
                assert!(pending.rect.left() > left);
                assert_eq!(pending.rect.left(), first.rect.left());
                assert_eq!(first.rect.left(), last.rect.left());
            });
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn renders_matching_rows_and_replaces_jobs_without_reusing_old_results() {
        let ctx = egui::Context::default();
        let text = "ignore\nERROR timeout\nignore\ntimeout\n";
        let mut filter = PreviewFilter {
            input: "error, timeout".into(),
            ..Default::default()
        };
        assert!(filter.waiting_for_apply());
        filter.apply();
        assert!(!filter.waiting_for_apply());
        filter.start(&ctx, || Source::Small(text.into()));
        let start = Instant::now();
        loop {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    filter.controls(ui);
                    filter.show(ui, 1.0, text.len() as u64, None);
                });
            })
            .drop_without_applying_deltas();
            if filter.job.as_ref().is_some_and(|job| job.rows.len() == 2) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "filtered page did not load"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let job = filter.job.as_ref().unwrap();
        assert_eq!(
            job.rows,
            [(1, "ERROR timeout".to_string()), (3, "timeout".to_string())]
        );
        let first = job.cancelled.clone();
        filter.input = ["x"; 11].join(",");
        filter.apply();
        assert!(filter.validation_error.is_some());
        assert!(!first.load(Ordering::Relaxed));

        filter.input = "missing".into();
        assert!(filter.waiting_for_apply());
        filter.apply();
        assert!(!filter.waiting_for_apply());
        assert!(first.load(Ordering::Relaxed));
        filter.start(&ctx, || Source::Small(text.into()));
        let job = filter.job.as_ref().unwrap();
        let second = job.cancelled.clone();
        let start = Instant::now();
        while !job.results.lock().unwrap().complete {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "zero-result scan did not finish"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(job.results.lock().unwrap().count, 0);
        filter.reset();
        assert!(second.load(Ordering::Relaxed));
        assert!(!filter.active() && filter.input.is_empty());
    }
}
