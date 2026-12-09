use crate::preview_filter::PreviewFilter;
use eframe::egui::{self, Color32, FontId, Ui};
use std::ops::Range;
use std::sync::Arc;
use winfinder_preview::filter;

pub const FIND_RESULT_LIMIT: usize = 100_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    Filter,
    Find,
}

impl SearchMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Filter => "필터",
            Self::Find => "찾기",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Filter => Self::Find,
            Self::Find => Self::Filter,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchAction {
    None,
    Toggle,
    ApplyFilter,
    Find,
    Clear,
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FindStatus {
    pub searched: bool,
    pub count: usize,
    pub capped: bool,
    pub busy: bool,
    pub progress: Option<(u64, u64)>,
    pub stale: bool,
    pub enabled: bool,
}

pub fn search_toolbar(
    ui: &mut Ui,
    filter: &mut PreviewFilter,
    mode: &mut SearchMode,
    find: FindStatus,
    request_focus: bool,
) -> SearchAction {
    let mut action = SearchAction::None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .button(mode.label())
            .on_hover_text("클릭하여 문자열 필터와 찾기 전환")
            .clicked()
        {
            *mode = mode.toggled();
            action = SearchAction::Toggle;
        }
        let response = ui.add(
            egui::TextEdit::singleline(filter.query_mut())
                .desired_width(220.0)
                .hint_text(match *mode {
                    SearchMode::Filter => "예: ERROR, timeout",
                    SearchMode::Find => "찾을 문자열",
                }),
        );
        if request_focus {
            response.request_focus();
        }
        let enter = response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
        ui.checkbox(filter.case_sensitive_mut(), "대소문자 구분");
        match *mode {
            SearchMode::Filter => {
                if ui.button("적용").clicked() || enter {
                    action = SearchAction::ApplyFilter;
                }
                if ui.button("초기화").clicked() {
                    action = SearchAction::Clear;
                }
            }
            SearchMode::Find => {
                let enabled = find.enabled && !filter.query().trim().is_empty();
                if ui.add_enabled(enabled, egui::Button::new("검색")).clicked()
                    || (enabled && enter)
                {
                    action = SearchAction::Find;
                }
                if ui.button("지우기").clicked() {
                    action = SearchAction::Clear;
                }
                let can_navigate = find.searched && find.count > 0;
                if ui
                    .add_enabled(can_navigate, egui::Button::new("이전"))
                    .clicked()
                {
                    action = SearchAction::Previous;
                }
                if ui
                    .add_enabled(can_navigate, egui::Button::new("다음"))
                    .clicked()
                {
                    action = SearchAction::Next;
                }
                if find.busy {
                    if let Some((done, total)) = find.progress {
                        ui.label(format!(
                            "검색 중… {:.0}%",
                            done as f32 * 100.0 / total.max(1) as f32
                        ));
                    } else {
                        ui.label("검색 중…");
                    }
                } else if find.searched {
                    if find.capped {
                        ui.label("100,000건 이상");
                    } else {
                        ui.label(format!("{}건", find.count));
                    }
                }
            }
        }
    });
    if *mode == SearchMode::Filter {
        if let Some(error) = filter.validation_error() {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if filter.waiting_for_apply() && !filter.query().trim().is_empty() {
            ui.label(
                egui::RichText::new("Enter 또는 적용을 눌러 필터를 적용하세요.")
                    .color(Color32::GRAY)
                    .size(10.0),
            );
        }
    } else {
        if !find.enabled {
            ui.label(
                egui::RichText::new("인덱싱이 끝나면 찾기를 사용할 수 있습니다.")
                    .color(Color32::GRAY)
                    .size(10.0),
            );
        } else if find.stale {
            ui.label(
                egui::RichText::new("Enter 또는 검색을 눌러 찾기를 갱신하세요.")
                    .color(Color32::GRAY)
                    .size(10.0),
            );
        }
    }
    action
}

#[derive(Default)]
pub struct FindResults {
    pub matches: Vec<u64>,
    pub occurrences: usize,
    pub capped: bool,
    pub query: String,
    pub case_sensitive: bool,
    pub searched: bool,
}

impl FindResults {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn stale(&self, query: &str, case_sensitive: bool) -> bool {
        self.searched && (self.query != query || self.case_sensitive != case_sensitive)
    }
}

pub fn scan_text(text: &str, query: &str, case_sensitive: bool) -> FindResults {
    let mut results = FindResults {
        query: query.to_owned(),
        case_sensitive,
        searched: true,
        ..Default::default()
    };
    if query.is_empty() {
        return results;
    }
    for (line, content) in filter::text_lines(text).enumerate() {
        let ranges = find_ranges(content, query, case_sensitive);
        if ranges.is_empty() {
            continue;
        }
        results.matches.push(line as u64);
        results.occurrences += ranges.len();
        if results.occurrences >= FIND_RESULT_LIMIT {
            results.occurrences = FIND_RESULT_LIMIT;
            results.capped = true;
            break;
        }
    }
    results
}

pub fn move_match(matches: &[u64], scroll: &mut f32, row_height: f32, next: bool) {
    if matches.is_empty() {
        return;
    }
    let current = (*scroll / row_height.max(1.0)).max(0.0) as u64;
    let target = if next {
        matches.iter().position(|line| *line > current).unwrap_or(0)
    } else {
        matches
            .iter()
            .rposition(|line| *line < current)
            .unwrap_or(matches.len() - 1)
    };
    *scroll = matches[target] as f32 * row_height;
}

pub fn find_ranges(text: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() || text.is_empty() {
        return Vec::new();
    }
    if case_sensitive {
        return text
            .match_indices(query)
            .map(|(start, matched)| start..start + matched.len())
            .collect();
    }
    if text.is_ascii() && query.is_ascii() {
        let haystack = text.to_ascii_lowercase();
        let needle = query.to_ascii_lowercase();
        return haystack
            .match_indices(needle.as_str())
            .map(|(start, matched)| start..start + matched.len())
            .collect();
    }
    find_ranges_unicode(text, query)
}

fn find_ranges_unicode(text: &str, query: &str) -> Vec<Range<usize>> {
    let lowered_text = text.to_lowercase();
    let lowered_query = query.to_lowercase();
    if lowered_query.is_empty() {
        return Vec::new();
    }
    if lowered_text.len() == text.len() {
        lowered_text
            .match_indices(lowered_query.as_str())
            .map(|(start, matched)| start..start + matched.len())
            .collect()
    } else {
        find_ranges_expanding(text, &lowered_query)
    }
}

fn find_ranges_expanding(text: &str, lowered_query: &str) -> Vec<Range<usize>> {
    let needle: Vec<char> = lowered_query.chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut flat = Vec::new();
    let mut char_at = Vec::new();
    for (index, (_, ch)) in chars.iter().enumerate() {
        for lowered in ch.to_lowercase() {
            flat.push(lowered);
            char_at.push(index);
        }
    }
    let mut ranges = Vec::new();
    let mut at = 0;
    while at + needle.len() <= flat.len() {
        if flat[at..at + needle.len()] == needle[..] {
            let start_char = char_at[at];
            let end_char = char_at[at + needle.len() - 1] + 1;
            let start = chars[start_char].0;
            let end = chars.get(end_char).map_or(text.len(), |(byte, _)| *byte);
            ranges.push(start..end);
            at += needle.len();
        } else {
            at += 1;
        }
    }
    ranges
}

pub fn highlighted_job(
    ui: &Ui,
    text: &str,
    ranges: &[Range<usize>],
    font: FontId,
) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let normal = TextFormat {
        font_id: font,
        color: ui.visuals().text_color(),
        ..Default::default()
    };
    let mut highlighted = normal.clone();
    highlighted.background = Color32::YELLOW;
    highlighted.color = Color32::BLACK;
    let mut job = LayoutJob::default();
    let mut end = 0;
    for range in ranges {
        let start = range.start.min(text.len());
        let stop = range.end.min(text.len());
        if start < end || start >= stop || text.get(start..stop).is_none() {
            continue;
        }
        job.append(&text[end..start], 0.0, normal.clone());
        job.append(&text[start..stop], 0.0, highlighted.clone());
        end = stop;
    }
    job.append(&text[end..], 0.0, normal);
    job
}

pub struct TextRows {
    text: Arc<str>,
    starts: Vec<u32>,
}

impl TextRows {
    pub fn new(text: Arc<str>) -> Self {
        let bytes = text.as_bytes();
        let mut starts = vec![0u32];
        let mut at = 0;
        while at < bytes.len() {
            match bytes[at] {
                b'\n' => starts.push((at + 1) as u32),
                b'\r' => {
                    if bytes.get(at + 1) == Some(&b'\n') {
                        at += 1;
                    }
                    starts.push((at + 1) as u32);
                }
                _ => {}
            }
            at += 1;
        }
        if starts.last().copied() == Some(bytes.len() as u32) {
            starts.pop();
        }
        Self { text, starts }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line(&self, index: usize) -> &str {
        let start = self.starts[index] as usize;
        let end = self
            .starts
            .get(index + 1)
            .map_or(self.text.len(), |byte| *byte as usize);
        self.text[start..end].trim_end_matches(['\r', '\n'])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn finds_literal_ranges_with_case_sensitivity() {
        assert_eq!(find_ranges("Error error ERROR", "error", true), [6..11]);
        assert_eq!(
            find_ranges("Error error ERROR", "error", false),
            [0..5, 6..11, 12..17]
        );
        assert!(find_ranges("nothing", "error", false).is_empty());
        assert!(find_ranges("", "error", false).is_empty());
        assert!(find_ranges("error", "", false).is_empty());
    }

    #[test]
    fn finds_non_ascii_ranges_without_losing_original_offsets() {
        assert_eq!(
            find_ranges("한글 ERROR 한글", "한글", false),
            [0..6, 13..19]
        );
        assert_eq!(find_ranges("Äpfel äpfel", "ÄPFEL", false), [0..6, 7..13]);
    }

    #[test]
    fn scans_text_and_counts_occurrences_by_line() {
        let text = "ignore\nERROR timeout\nignore\nTimeOut ERROR\n";
        let results = scan_text(text, "error", false);
        assert_eq!(results.matches, [1, 3]);
        assert_eq!(results.occurrences, 2);
        assert!(!results.capped);
        assert!(results.searched);
        assert!(!results.stale("error", false));
        assert!(results.stale("error", true));
        assert!(results.stale("missing", false));
    }

    #[test]
    fn text_rows_matches_line_splitting_rules() {
        let rows = TextRows::new("a\nb\r\nc\rd\n".into());
        assert_eq!(rows.line_count(), 4);
        assert_eq!(rows.line(0), "a");
        assert_eq!(rows.line(1), "b");
        assert_eq!(rows.line(2), "c");
        assert_eq!(rows.line(3), "d");

        let rows = TextRows::new("a\n".into());
        assert_eq!(rows.line_count(), 1);
        assert_eq!(rows.line(0), "a");

        let rows = TextRows::new("".into());
        assert_eq!(rows.line_count(), 0);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn highlighted_job_marks_each_range_without_dropping_text() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let job =
                    highlighted_job(ui, "hello world", &[0..5, 6..11], FontId::monospace(12.0));
                assert_eq!(job.text, "hello world");
                let marked = job
                    .sections
                    .iter()
                    .filter(|section| section.format.background == Color32::YELLOW)
                    .count();
                assert_eq!(marked, 2);
                let clipped = highlighted_job(ui, "hello", &[0..99], FontId::monospace(12.0));
                assert_eq!(clipped.text, "hello");
            });
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn toolbar_renders_without_actions_when_nothing_is_clicked() {
        let ctx = egui::Context::default();
        let mut filter = PreviewFilter::default();
        *filter.query_mut() = "error".into();
        let mut mode = SearchMode::Filter;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let action = search_toolbar(
                    ui,
                    &mut filter,
                    &mut mode,
                    FindStatus {
                        enabled: true,
                        ..Default::default()
                    },
                    false,
                );
                assert_eq!(action, SearchAction::None);
            });
        })
        .drop_without_applying_deltas();
        assert_eq!(mode, SearchMode::Filter);
    }

    #[test]
    fn move_match_wraps_and_uses_row_height() {
        let matches = [2u64, 5, 9];
        let mut scroll = 0.0;
        move_match(&matches, &mut scroll, 10.0, true);
        assert_eq!(scroll, 20.0);
        move_match(&matches, &mut scroll, 10.0, true);
        assert_eq!(scroll, 50.0);
        move_match(&matches, &mut scroll, 10.0, true);
        assert_eq!(scroll, 90.0);
        move_match(&matches, &mut scroll, 10.0, true);
        assert_eq!(scroll, 20.0);
        move_match(&matches, &mut scroll, 10.0, false);
        assert_eq!(scroll, 90.0);
    }
}
