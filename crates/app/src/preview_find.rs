use eframe::egui::{self, Ui};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use winfinder_preview::filter::{self, Matcher, Results, Scan};

type Progress<'a> = &'a mut dyn FnMut(u64, u64);

enum Event<T> {
    Progress(u64, u64),
    Finished(Result<T, String>),
}

pub struct Task<T> {
    cancel: Arc<AtomicBool>,
    rx: Receiver<Event<T>>,
    progress: (u64, u64),
}

impl<T: Send + 'static> Task<T> {
    pub fn start(
        ctx: &egui::Context,
        work: impl FnOnce(&AtomicBool, Progress<'_>) -> Result<T, String> + Send + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = cancel.clone();
        let ctx = ctx.clone();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            let result = work(&cancelled, &mut |done, total| {
                if last.elapsed() >= std::time::Duration::from_millis(80) {
                    let _ = tx.send(Event::Progress(done, total));
                    ctx.request_repaint();
                    last = std::time::Instant::now();
                }
            });
            if !cancelled.load(Ordering::Relaxed) && tx.send(Event::Finished(result)).is_ok() {
                ctx.request_repaint();
            }
        });
        Self {
            cancel,
            rx,
            progress: (0, 0),
        }
    }

    pub fn poll(&mut self) -> Option<Result<T, String>> {
        loop {
            match self.rx.try_recv() {
                Ok(Event::Progress(done, total)) => self.progress = (done, total),
                Ok(Event::Finished(result)) => return Some(result),
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    return Some(Err("검색이 중단되었습니다.".into()));
                }
            }
        }
    }

    pub fn status(&self, ui: &mut Ui) {
        let (done, total) = self.progress;
        if total == 0 {
            ui.label("검색 중…");
        } else {
            ui.add(
                egui::ProgressBar::new(done as f32 / total as f32)
                    .text("검색 중…")
                    .show_percentage(),
            );
        }
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct FindBar {
    pub open: bool,
    pub current: usize,
    input: String,
    focus: bool,
}

impl FindBar {
    pub fn open(&mut self) {
        self.open = true;
        self.focus = true;
    }

    pub fn query(&mut self, ui: &mut Ui, hint: &str) -> Option<String> {
        let response = ui.add(
            egui::TextEdit::singleline(&mut self.input)
                .desired_width(170.0)
                .hint_text(hint),
        );
        if std::mem::take(&mut self.focus) {
            response.request_focus();
        }
        let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        (ui.button("찾기").clicked() || enter).then(|| self.input.clone())
    }

    pub fn navigate(&mut self, ui: &mut Ui, count: usize) -> bool {
        let previous = ui
            .add_enabled(count > 0, egui::Button::new("이전 일치"))
            .clicked();
        let next = ui
            .add_enabled(count > 0, egui::Button::new("다음 일치"))
            .clicked();
        if previous {
            self.current = self.current.checked_sub(1).unwrap_or(count - 1);
        }
        if next {
            self.current = (self.current + 1) % count;
        }
        if count > 0 {
            ui.label(format!("일치 {} / {count}", self.current + 1));
        }
        previous || next
    }
}

struct TextHits {
    text: Arc<str>,
    offsets: Results,
    matcher: Matcher,
}

struct Snippet {
    rank: usize,
    line: usize,
    before: String,
    found: String,
    after: String,
}

impl TextHits {
    fn snippet(&self, rank: usize) -> Option<Snippet> {
        let start = *self.offsets.page(rank, 1).first()?;
        let line = self.text[start..].split(['\r', '\n']).next()?;
        let found = self.matcher.first_match(line, &mut String::new())?;
        let (before, after) = (&line[..found.start], &line[found.end..]);
        let before_start = before
            .char_indices()
            .rev()
            .nth(160)
            .map_or(0, |(index, ch)| index + ch.len_utf8());
        let after_end = after
            .char_indices()
            .nth(160)
            .map_or(after.len(), |(index, _)| index);
        let found_text = &line[found];
        let found_end = found_text
            .char_indices()
            .nth(1024)
            .map_or(found_text.len(), |(index, _)| index);
        let line_number = filter::text_lines(&self.text[..start]).count() + 1;
        Some(Snippet {
            rank,
            line: line_number,
            before: if before_start == 0 {
                before.to_owned()
            } else {
                format!("…{}", &before[before_start..])
            },
            found: found_text[..found_end].to_owned(),
            after: if found_end == found_text.len() && after_end == after.len() {
                after.to_owned()
            } else if found_end != found_text.len() {
                "…".into()
            } else {
                format!("{}…", &after[..after_end])
            },
        })
    }
}

fn search_text(
    text: Arc<str>,
    query: String,
    case_sensitive: bool,
    cancelled: &AtomicBool,
    progress: Progress<'_>,
) -> io::Result<TextHits> {
    let matcher = Matcher::new(&[query], case_sensitive)?;
    let offsets = std::sync::Mutex::new(Results::default());
    let mut notify = || {};
    let mut scan = Scan::new(&offsets, cancelled, &mut notify);
    let mut scratch = String::new();
    for (row, line) in filter::text_lines(&text).enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let start = line.as_ptr() as usize - text.as_ptr() as usize;
        scan.record(
            start as u64,
            matcher.matches(line, &mut scratch).then_some(start),
        );
        if row.is_multiple_of(1024) {
            progress(start as u64, text.len() as u64);
        }
    }
    scan.finish(Ok(()));
    Ok(TextHits {
        text,
        offsets: offsets.into_inner().unwrap(),
        matcher,
    })
}

type TextSource = Box<dyn FnOnce(&AtomicBool) -> io::Result<Arc<str>> + Send>;

#[derive(Default)]
pub struct TextPanel {
    bar: FindBar,
    case_sensitive: bool,
    task: Option<Task<TextHits>>,
    result: Option<TextHits>,
    error: Option<String>,
    snippet: Option<Snippet>,
}

impl TextPanel {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        title: &str,
        open: bool,
        source: impl FnOnce() -> TextSource,
    ) {
        if open {
            self.bar.open();
        }
        if !self.bar.open {
            return;
        }
        if let Some(result) = self.task.as_mut().and_then(Task::poll) {
            self.task = None;
            match result {
                Ok(hits) => self.result = Some(hits),
                Err(error) => self.error = Some(error),
            }
        }
        let count = self.result.as_ref().map_or(0, |hits| hits.offsets.count);
        let (query, close) = ui
            .horizontal_wrapped(|ui| {
                ui.label(title);
                let query = self.bar.query(ui, "검색어");
                ui.checkbox(&mut self.case_sensitive, "대소문자 구분");
                self.bar.navigate(ui, count);
                (query, ui.button("닫기").clicked())
            })
            .inner;
        if close {
            *self = Self::default();
            return;
        }
        if let Some(query) = query {
            self.task = None;
            self.result = None;
            self.error = None;
            self.snippet = None;
            self.bar.current = 0;
            if !query.trim().is_empty() {
                let load = source();
                let case = self.case_sensitive;
                self.task = Some(Task::start(ui.ctx(), move |cancel, progress| {
                    load(cancel)
                        .and_then(|text| search_text(text, query, case, cancel, progress))
                        .map_err(|error| error.to_string())
                }));
            }
        }
        if let Some(task) = &self.task {
            task.status(ui);
        } else if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if let Some(hits) = &self.result {
            if self
                .snippet
                .as_ref()
                .is_none_or(|snippet| snippet.rank != self.bar.current)
            {
                self.snippet = hits.snippet(self.bar.current);
            }
            if let Some(snippet) = &self.snippet {
                ui.label(format!("{}행", snippet.line));
                egui::ScrollArea::vertical()
                    .id_salt("extracted-find-context")
                    .max_height(84.0)
                    .show(ui, |ui| {
                        let plain = egui::text::TextFormat::simple(
                            egui::TextStyle::Body.resolve(ui.style()),
                            ui.visuals().text_color(),
                        );
                        let mut job = egui::text::LayoutJob::default();
                        job.append(&snippet.before, 0.0, plain.clone());
                        job.append(
                            &snippet.found,
                            0.0,
                            egui::text::TextFormat {
                                background: ui.visuals().selection.bg_fill,
                                ..plain.clone()
                            },
                        );
                        job.append(&snippet.after, 0.0, plain);
                        ui.add(egui::Label::new(job).wrap().selectable(true));
                    });
            } else {
                ui.label("일치하는 줄이 없습니다.");
            }
        }
        ui.separator();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_markdown_or_office_lines_and_keeps_long_unicode_match_in_context() {
        let text = format!(
            "heading\r\n\r\n{} İTEM tail\nfooter: item\n",
            "한글".repeat(4096)
        );
        let hits = search_text(
            text.into(),
            "item".into(),
            false,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(hits.offsets.count, 1);
        assert_eq!(hits.snippet(0).unwrap().line, 4);
        let text = format!("heading\r\n\r\n{} İTEM tail\n", "한글".repeat(4096));
        let hits = search_text(
            text.into(),
            "i\u{307}tem".into(),
            false,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        let snippet = hits.snippet(0).unwrap();
        assert_eq!(snippet.line, 3);
        assert!(snippet.before.starts_with('…'));
        assert_eq!(snippet.found, "İTEM");
        assert_eq!(snippet.after, " tail");
    }
}
