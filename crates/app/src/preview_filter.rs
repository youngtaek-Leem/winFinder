use eframe::egui::text::{ByteIndex, CCursor, CharIndex, LayoutJob, LayoutSection, TextFormat};
use eframe::egui::{self, Color32, FontId, Galley, RichText, Ui};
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Filter,
    Search,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Filter => "필터",
            Self::Search => "검색",
        }
    }

    fn toggled(self) -> Self {
        match self {
            Self::Filter => Self::Search,
            Self::Search => Self::Filter,
        }
    }
}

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
    draw_preview_row(ui, row_height, font, RichText::new(text), number)
}

fn draw_preview_row(
    ui: &mut Ui,
    row_height: f32,
    font: &FontId,
    text: RichText,
    number: RowNumber,
) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(0.0, row_height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_height(row_height);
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
                egui::Label::new(text.font(font.clone()))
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
    fn row_count(&self) -> usize {
        match self {
            Self::Small(text) => filter::text_lines(text).count(),
            Self::Text { index, .. } => index.lock().unwrap().line_count as usize,
            Self::Blf { index, .. } => index.lock().unwrap().progress().frames,
        }
    }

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
            Self::Small(_) => unreachable!("wrapped previews read directly from memory"),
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

enum DocumentTarget {
    Start,
    End,
    Match(usize),
}

#[derive(PartialEq)]
struct DocumentLayout {
    mode: Mode,
    matches: usize,
    width: f32,
    scale: f32,
    font: FontId,
    highlight: Color32,
}

impl DocumentLayout {
    fn build(&self, text: &str, matched_rows: Vec<usize>) -> LayoutJob {
        let searching = self.mode == Mode::Search;
        let mut matched_rows = matched_rows.into_iter().peekable();
        let mut layout = LayoutJob::default();
        layout.wrap.max_width = self.width;
        let plain = TextFormat::simple(self.font.clone(), Color32::PLACEHOLDER);
        let mut first = true;
        for (row, line) in filter::text_lines(text).enumerate() {
            let matches = matched_rows.next_if_eq(&row).is_some();
            if !searching && !matches {
                continue;
            }
            let start = ByteIndex(layout.text.len());
            if !first {
                layout.text.push('\n');
            }
            first = false;
            layout.text.push_str(line);
            let end = ByteIndex(layout.text.len());
            let background = if searching && matches {
                self.highlight
            } else {
                Color32::TRANSPARENT
            };
            if let Some(section) = layout.sections.last_mut()
                && section.format.background == background
            {
                section.byte_range.end = end;
            } else {
                layout.sections.push(LayoutSection {
                    leading_space: 0.0,
                    byte_range: start..end,
                    format: TextFormat {
                        background,
                        ..plain.clone()
                    },
                });
            }
        }
        if searching && text.ends_with(['\r', '\n']) {
            layout.append("\n", 0.0, plain);
        }
        layout
    }
}

struct Job {
    source: Source,
    source_rows: usize,
    results: Arc<Mutex<Results>>,
    cancelled: Arc<AtomicBool>,
    request: Option<(Mode, Receiver<PageResult>)>,
    first: usize,
    rows: Vec<Row>,
    read_error: Option<String>,
    scroll: f32,
    segment: usize,
    current_match: Option<(usize, usize)>,
    document: Option<(DocumentLayout, Arc<Galley>)>,
    document_target: Option<DocumentTarget>,
}

impl Job {
    fn go_to_match(&mut self, rank: usize, pitch: f32) {
        let row = self.results.lock().unwrap().page(rank, 1).first().copied();
        if let Some(row) = row {
            self.current_match = Some((rank, row));
            if matches!(self.source, Source::Small(_)) {
                self.document_target = Some(DocumentTarget::Match(row));
            } else {
                self.segment = row / SEGMENT_ROWS;
                self.scroll = (row % SEGMENT_ROWS).saturating_sub(2) as f32 * pitch;
            }
        }
    }

    fn show_document(&mut self, ui: &mut Ui, mode: Mode, matches: usize, font: FontId) {
        let Source::Small(text) = &self.source else {
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("preview-query-document")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let key = DocumentLayout {
                    mode,
                    matches,
                    width: ui.available_width(),
                    scale: ui.pixels_per_point(),
                    font,
                    highlight: ui.visuals().selection.bg_fill,
                };
                if self
                    .document
                    .as_ref()
                    .is_none_or(|(cached, _)| *cached != key)
                {
                    let matched_rows = self.results.lock().unwrap().page(0, matches);
                    let layout = key.build(text, matched_rows);
                    let galley = ui.fonts_mut(|fonts| fonts.layout_job(layout));
                    self.document = Some((key, galley));
                }
                let (_, galley) = self.document.as_ref().unwrap();
                let response = ui.add(egui::Label::new(galley.clone()).selectable(true));
                if let Some(target) = self.document_target.take() {
                    let (rect, align) = match target {
                        DocumentTarget::Start => (response.rect, egui::Align::Min),
                        DocumentTarget::End => (response.rect, egui::Align::Max),
                        DocumentTarget::Match(row) => {
                            let index = galley
                                .job
                                .text
                                .split_inclusive('\n')
                                .take(row)
                                .map(|line| line.chars().count())
                                .sum();
                            let cursor = CCursor {
                                index: CharIndex(index),
                                prefer_next_row: true,
                            };
                            let rect = galley
                                .pos_from_cursor(cursor)
                                .translate(response.rect.min.to_vec2());
                            (rect, egui::Align::Center)
                        }
                    };
                    ui.scroll_to_rect_animation(
                        rect,
                        Some(align),
                        egui::style::ScrollAnimation::none(),
                    );
                }
            });
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct PreviewFilter {
    mode: Mode,
    focus_search: bool,
    input: String,
    case_sensitive: bool,
    validation_error: Option<&'static str>,
    pending: Option<(Vec<String>, bool)>,
    job: Option<Job>,
    worker_gate: Arc<Mutex<()>>,
}

impl PreviewFilter {
    pub fn open_search(&mut self) {
        if self.mode != Mode::Search {
            self.toggle_mode();
        }
        self.focus_search = true;
    }

    pub fn controls(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(self.mode.label())
                .on_hover_text(format!("{} 모드로 전환", self.mode.toggled().label()))
                .clicked()
            {
                self.toggle_mode();
            }
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .desired_width(210.0)
                    .hint_text("예: ERROR, timeout"),
            );
            if std::mem::take(&mut self.focus_search) {
                response.request_focus();
            }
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

    fn toggle_mode(&mut self) {
        self.mode = self.mode.toggled();
        if let Some(job) = &mut self.job {
            job.rows.clear();
            job.read_error = None;
            job.scroll = 0.0;
            job.segment = 0;
            job.current_match = None;
            job.document_target = Some(DocumentTarget::Start);
        }
    }

    fn apply(&mut self) {
        match filter::terms(&self.input) {
            Ok(terms) => {
                self.validation_error = None;
                self.job = None;
                self.pending = (!terms.is_empty()).then_some((terms, self.case_sensitive));
            }
            Err(error) => self.validation_error = Some(error),
        }
    }

    fn reset(&mut self) {
        self.input.clear();
        self.validation_error = None;
        self.cancel();
    }

    pub fn active(&self) -> bool {
        self.pending.is_some() || self.job.is_some()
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
            source_rows: source.row_count(),
            source,
            results,
            cancelled,
            request: None,
            first: 0,
            rows: Vec::new(),
            read_error: None,
            scroll: 0.0,
            segment: 0,
            current_match: None,
            document: None,
            document_target: Some(DocumentTarget::Start),
        });
    }

    pub fn show(&mut self, ui: &mut Ui, zoom: f32, size: u64, blf_width: Option<usize>) {
        let mode = self.mode;
        let Some(job) = &mut self.job else {
            ui.label("인덱싱이 끝나면 적용합니다.");
            return;
        };
        if let Some((requested_mode, request)) = &job.request {
            match request.try_recv() {
                Ok(Ok((first, rows))) => {
                    if *requested_mode == mode {
                        job.first = first;
                        job.rows = rows;
                    }
                    job.request = None;
                }
                Ok(Err(error)) => {
                    if *requested_mode == mode {
                        job.read_error = Some(error.to_string());
                    }
                    job.request = None;
                }
                Err(TryRecvError::Disconnected) => {
                    if *requested_mode == mode {
                        job.read_error = Some("미리보기 읽기가 중단되었습니다.".into());
                    }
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
        let searching = mode == Mode::Search;
        let document = matches!(job.source, Source::Small(_));
        let total_rows = if searching { job.source_rows } else { count };
        let segments = if document {
            1
        } else {
            total_rows.div_ceil(SEGMENT_ROWS).max(1)
        };
        if searching && count > 0 && job.current_match.is_none() {
            job.go_to_match(0, pitch);
        }
        ui.horizontal_wrapped(|ui| {
            let current = job.current_match.map(|(rank, _)| rank);
            ui.label(current.map_or_else(
                || format!("일치 {count}개"),
                |rank| format!("일치 {} / {count}", rank + 1),
            ));
            if searching {
                let previous = ui.add_enabled(count > 0, egui::Button::new("이전 일치"));
                let next = ui.add_enabled(count > 0, egui::Button::new("다음 일치"));
                if let Some(rank) = current {
                    if previous.clicked() {
                        job.go_to_match(if rank == 0 { count - 1 } else { rank - 1 }, pitch);
                    }
                    if next.clicked() {
                        job.go_to_match((rank + 1) % count, pitch);
                    }
                }
            }
            if ui
                .add_enabled(total_rows > 0, egui::Button::new("처음"))
                .clicked()
            {
                job.segment = 0;
                job.scroll = 0.0;
                if document {
                    job.document_target = Some(DocumentTarget::Start);
                }
            }
            if ui
                .add_enabled(total_rows > 0, egui::Button::new("끝"))
                .clicked()
            {
                job.segment = segments - 1;
                job.scroll = (total_rows - job.segment * SEGMENT_ROWS) as f32 * pitch;
                if document {
                    job.document_target = Some(DocumentTarget::End);
                }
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
            let operation = if searching { "검색" } else { "필터 적용" };
            ui.add(
                egui::ProgressBar::new(progress)
                    .text(format!("{operation} 중… {:.0}%", progress * 100.0)),
            );
        } else if count == 0 {
            ui.label("일치하는 줄이 없습니다.");
        }
        if total_rows == 0 && blf_width.is_none() {
            return;
        }
        if document {
            job.show_document(ui, mode, count, font);
            return;
        }

        let segment_first = job.segment * SEGMENT_ROWS;
        let row_count = (total_rows - segment_first).min(SEGMENT_ROWS);
        let char_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0'));
        let numbered = matches!(job.source, Source::Text { .. });
        let mut wanted = None;
        let output = egui::ScrollArea::horizontal()
            .id_salt("preview-query-horizontal")
            .show(ui, |ui| {
                if let Some(width) = blf_width {
                    ui.set_min_width(width as f32 * char_width);
                    preview_row(ui, row_height, &font, blf::ROW_HEADER, RowNumber::Hidden);
                }
                egui::ScrollArea::vertical()
                    .id_salt("preview-query-vertical")
                    .vertical_scroll_offset(job.scroll)
                    .auto_shrink([false, false])
                    .show_rows(ui, row_height, row_count, |ui, range| {
                        let page = (
                            segment_first + range.start,
                            (range.len() + 32)
                                .max(PAGE_ROWS)
                                .min(row_count - range.start),
                        );
                        let matched: Vec<_> = if searching {
                            let results = job.results.lock().unwrap();
                            range
                                .clone()
                                .map(|row| results.contains(segment_first + row))
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let first_visible = range.start;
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
                            let mut text =
                                RichText::new(cached.map_or("…", |(_, text)| text.as_str()));
                            if cached.is_some() && matched.get(row - first_visible) == Some(&true) {
                                let visuals = ui.visuals();
                                let color = if job.current_match.is_some_and(|(_, row)| row == rank)
                                {
                                    visuals.selection.bg_fill
                                } else {
                                    visuals.widgets.active.weak_bg_fill
                                };
                                text = text.background_color(color);
                            }
                            ui.push_id(("preview-query-row", mode.label(), rank), |ui| {
                                draw_preview_row(ui, row_height, &font, text, number);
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
            let rows = if searching {
                (first..first + count).collect()
            } else {
                job.results.lock().unwrap().page(first, count)
            };
            let (tx, rx) = channel();
            let source = job.source.clone();
            let cancelled = job.cancelled.clone();
            let ctx = ui.ctx().clone();
            job.request = Some((mode, rx));
            thread::spawn(move || {
                let result = source.read(&rows, &cancelled).and_then(|loaded| {
                    if loaded.len() != rows.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "미리보기 줄을 읽을 수 없습니다.",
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
                let pitch = 18.0 + ui.spacing().item_spacing.y;
                assert_eq!(short.rect.center().y - header.rect.center().y, pitch);
                assert_eq!(long.rect.center().y - short.rect.center().y, pitch);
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
    fn toggles_between_matching_rows_and_search_context_and_replaces_jobs_on_apply() {
        let ctx = egui::Context::default();
        let long_line = format!("ERROR timeout {}", "details ".repeat(24));
        let text = format!("before\r\n{long_line}\r\n\r\nafter\ntimeout\n");
        let mut filter = PreviewFilter {
            input: "error, timeout".into(),
            ..Default::default()
        };
        filter.apply();
        filter.start(&ctx, || Source::Small(text.as_str().into()));
        let load_layout = |filter: &mut PreviewFilter, count| {
            let start = Instant::now();
            loop {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 300.0),
                    )),
                    ..Default::default()
                };
                ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        filter.controls(ui);
                        filter.show(ui, 1.0, text.len() as u64, None);
                    });
                })
                .drop_without_applying_deltas();
                if let Some((key, galley)) = filter.job.as_ref().unwrap().document.as_ref()
                    && key.matches == count
                    && key.mode == filter.mode
                {
                    return galley.clone();
                }
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "preview page did not load"
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        let filtered = load_layout(&mut filter, 2);
        assert_eq!(filtered.job.text, format!("{long_line}\ntimeout"));
        assert!(filtered.rows.len() > 2, "long matching line did not wrap");
        let first = filter.job.as_ref().unwrap().cancelled.clone();
        filter.toggle_mode();
        assert!(filter.mode == Mode::Search);
        let search = load_layout(&mut filter, 2);
        assert_eq!(search.job.text, text.replace("\r\n", "\n"));
        assert!(search.rows.len() > 6, "long search result did not wrap");
        let highlighted: Vec<_> = search
            .job
            .sections
            .iter()
            .filter(|section| section.format.background != Color32::TRANSPARENT)
            .map(|section| {
                search.job.text[section.byte_range.start.0..section.byte_range.end.0]
                    .trim_matches('\n')
            })
            .collect();
        assert_eq!(highlighted, [long_line.as_str(), "timeout"]);
        let job = filter.job.as_mut().unwrap();
        assert_eq!(job.current_match, Some((0, 1)));
        job.go_to_match(1, 21.0);
        assert_eq!(job.current_match, Some((1, 4)));
        filter.toggle_mode();
        assert!(filter.mode == Mode::Filter);
        assert_eq!(load_layout(&mut filter, 2).job.text, filtered.job.text);
        assert!(!first.load(Ordering::Relaxed));

        filter.input = ["x"; 11].join(",");
        filter.apply();
        assert!(filter.validation_error.is_some());
        assert!(!first.load(Ordering::Relaxed));

        filter.input = "missing".into();
        filter.apply();
        assert!(first.load(Ordering::Relaxed));
        filter.start(&ctx, || Source::Small(text.as_str().into()));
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
        filter.toggle_mode();
        assert_eq!(load_layout(&mut filter, 0).job.text, search.job.text);
        assert!(filter.job.as_ref().unwrap().current_match.is_none());
        filter.reset();
        assert!(second.load(Ordering::Relaxed));
        assert!(!filter.active() && filter.input.is_empty());
    }
}
