use eframe::egui;
use std::path::{Path, PathBuf};
#[cfg(all(windows, feature = "portable-windows"))]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use winfinder_core::OneDriveStatus;
use winfinder_search::{
    ContentHit, Event, FileHit, HitMetadata, Location, MailHit, NameSearchMode, Preview,
    RESULT_PAGE_SIZE, ResultColumn, ResultOrder, Results, Search, Status, result_type,
};

const FILES: &str = "winfinder-file-search";
const CONTENT: &str = "winfinder-content-search";
const MAIL: &str = "winfinder-mail-search";
const ROW_HEIGHT: f32 = 28.0;
const COPY_COLUMN: f32 = 40.0;
const TEXT_PADDING: f32 = 8.0;
const HEADER_HEIGHT: f32 = 30.0;
const STATUS_COLUMN: usize = 1;
const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1_500);
const HEADERS: [(ResultColumn, &str); 5] = [
    (ResultColumn::Name, "Name"),
    (ResultColumn::Status, "Status"),
    (ResultColumn::Modified, "Date Modified"),
    (ResultColumn::Type, "Type"),
    (ResultColumn::Folder, "Folder Path"),
];
const MAIL_HEADERS: [&str; 5] = ["From", "To", "Subject", "Received", "Sent"];
const MAIL_WIDTHS: [f32; 5] = [140.0, 140.0, 220.0, 153.0, 153.0];
const COLUMN_WIDTHS: [f32; HEADERS.len()] = [260.0, 155.0, 155.0, 85.0, 360.0];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PreviewTarget {
    File(PathBuf),
    Pst {
        location: Location,
        title: String,
        query: String,
    },
}

impl PreviewTarget {
    pub(crate) fn path(&self) -> &Path {
        match self {
            Self::File(path) => path,
            Self::Pst { location, .. } => &location.path,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchPreviewList {
    Files,
    Content,
}

pub(crate) struct SearchPreviewOrigin {
    list: SearchPreviewList,
    name_mode: NameSearchMode,
    query: String,
    offset: usize,
    location: Location,
}

pub(crate) enum Action {
    Navigate(PathBuf),
    Open(PathBuf),
    Properties(PathBuf),
    Preview(PreviewTarget, SearchPreviewOrigin),
    ReadMail(PreviewTarget),
    Status(String),
}

pub(crate) struct SearchUi {
    engine: Search,
    files: Window,
    content: Window,
    mail: Window,
    clipboard: Option<arboard::Clipboard>,
    preview: Option<Result<Preview, String>>,
    preview_id: u64,
    preview_bytes: Option<usize>,
    notice: Option<String>,
    #[cfg(all(windows, feature = "portable-windows"))]
    ocr_paused: Arc<AtomicBool>,
}

struct Row {
    location: Location,
    title: String,
    cells: [String; HEADERS.len()],
    is_dir: bool,
    status: Option<OneDriveStatus>,
}

impl Row {
    fn new(
        location: Location,
        title: String,
        sender: &str,
        is_dir: bool,
        metadata: HitMetadata,
    ) -> Self {
        let name = if sender.is_empty() {
            title.clone()
        } else {
            format!("{title}  ·  {sender}")
        };
        let modified = metadata.modified.and_then(|nanos| {
            let nanos = u64::try_from(nanos).ok()?;
            std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_nanos(nanos))
        });
        let cells = [
            name,
            String::new(),
            crate::app::format_time(modified),
            result_type(&location.path, is_dir).to_owned(),
            location
                .path
                .parent()
                .unwrap_or(&location.path)
                .to_string_lossy()
                .into_owned(),
        ]
        .map(|text| text.replace(['\r', '\n', '\t'], " "));
        Self {
            location,
            title,
            cells,
            is_dir,
            status: metadata.status,
        }
    }

    fn copy_folder(&self) -> Option<&Path> {
        if self.is_dir {
            Some(&self.location.path)
        } else {
            self.location.path.parent()
        }
    }

    fn preview(&self, query: &str) -> Option<PreviewTarget> {
        if self.is_dir {
            None
        } else if self.location.node.is_some() {
            Some(PreviewTarget::Pst {
                location: self.location.clone(),
                title: self.title.clone(),
                query: query.to_owned(),
            })
        } else {
            Some(PreviewTarget::File(self.location.path.clone()))
        }
    }
}

impl From<FileHit> for Row {
    fn from(hit: FileHit) -> Self {
        let title = hit
            .path
            .file_name()
            .unwrap_or(hit.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Self::new(
            Location {
                path: hit.path,
                node: None,
                attachment: None,
            },
            title,
            "",
            hit.is_dir,
            hit.metadata,
        )
    }
}

impl From<ContentHit> for Row {
    fn from(hit: ContentHit) -> Self {
        Self::new(hit.location, hit.title, &hit.sender, false, hit.metadata)
    }
}

impl From<MailHit> for Row {
    fn from(hit: MailHit) -> Self {
        let local_time = |value: Option<i64>| {
            value
                .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
                .map_or_else(String::new, |utc| {
                    utc.with_timezone(&chrono::Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
        };
        let cells = [
            hit.from,
            hit.to,
            hit.subject.clone(),
            local_time(hit.received),
            local_time(hit.sent),
        ]
        .map(|value| value.replace(['\r', '\n', '\t'], " "));
        Self {
            location: hit.location,
            title: if hit.subject.is_empty() {
                "(제목 없음)".to_owned()
            } else {
                hit.subject
            },
            cells,
            is_dir: false,
            status: None,
        }
    }
}

#[derive(Default)]
struct Window {
    mail: bool,
    name_mode: NameSearchMode,
    open: bool,
    focus: bool,
    query: String,
    id: u64,
    revision: [u64; 2],
    offset: usize,
    results: Results<Row>,
    selected: Option<usize>,
    reveal_selection: bool,
    reset_scroll: bool,
    ime_composing: bool,
    folder_width: Option<(egui::FontId, f32, f32)>,
    widths: [Option<f32>; HEADERS.len()],
    resize_start: Option<f32>,
    order: Option<ResultOrder>,
    copy_feedback: Option<CopyFeedback>,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyMark {
    Complete,
    Failed,
}

struct CopyFeedback {
    location: Location,
    mark: CopyMark,
    until: f64,
}

impl Window {
    fn set_results<T: Into<Row>>(&mut self, results: Results<T>) {
        let selected = self
            .selected
            .map(|index| &self.results.hits[index].location);
        let hits: Vec<Row> = results.hits.into_iter().map(Into::into).collect();
        self.selected =
            selected.and_then(|location| hits.iter().position(|row| &row.location == location));
        self.results = Results {
            hits,
            total: results.total,
        };
        self.folder_width = None;
    }

    fn clear_results(&mut self) {
        self.results = Results::default();
        self.selected = None;
        self.reveal_selection = false;
        self.reset_scroll = true;
        self.folder_width = None;
    }

    fn move_selection(&mut self, delta: isize) {
        if let Some(last) = self.results.hits.len().checked_sub(1) {
            self.selected = Some(
                self.selected
                    .map_or(0, |index| index.saturating_add_signed(delta).min(last)),
            );
        }
    }

    fn step_preview(
        &mut self,
        origin: &mut SearchPreviewOrigin,
        steps: &[crate::preview_navigation::Direction],
    ) -> Option<PreviewTarget> {
        if !self.open
            || self.name_mode != origin.name_mode
            || self.query != origin.query
            || self.offset != origin.offset
        {
            return None;
        }
        let hits = &self.results.hits;
        let current = hits
            .iter()
            .position(|hit| hit.location == origin.location)?;
        let next = crate::preview_navigation::adjacent_file(current, hits.len(), steps, |index| {
            !hits[index].is_dir
        })?;
        let hit = &hits[next];
        let target = hit.preview(&self.query)?;
        origin.location = hit.location.clone();
        self.selected = Some(next);
        self.reveal_selection = true;
        Some(target)
    }

    fn automatic_folder_width(&mut self, ui: &egui::Ui, font: &egui::FontId) -> f32 {
        let scale = ui.pixels_per_point();
        if let Some((cached_font, cached_scale, width)) = &self.folder_width
            && cached_font == font
            && *cached_scale == scale
        {
            return *width;
        }
        let width = ui.fonts_mut(|fonts| {
            self.results
                .hits
                .iter()
                .map(|row| {
                    fonts
                        .layout_no_wrap(
                            row.cells[4].clone(),
                            font.clone(),
                            egui::Color32::PLACEHOLDER,
                        )
                        .size()
                        .x
                })
                .fold(0.0, f32::max)
        });
        self.folder_width = Some((font.clone(), scale, width));
        width
    }

    fn sort_by(&mut self, column: ResultColumn) {
        let descending = self
            .order
            .is_some_and(|order| order.column == column && !order.descending);
        self.order = Some(ResultOrder { column, descending });
        self.offset = 0;
        self.clear_results();
    }
}

impl SearchUi {
    pub fn new(ctx: &egui::Context, roots: Vec<PathBuf>, writable: bool) -> Self {
        #[cfg(all(windows, feature = "portable-windows"))]
        let (ocr, ocr_paused) = {
            let paused = Arc::new(AtomicBool::new(false));
            (crate::ocr::start(paused.clone()), paused)
        };
        #[cfg(not(all(windows, feature = "portable-windows")))]
        let ocr = None;
        let directory = std::env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("winFinder"))
            .or_else(|| {
                winfinder_core::state::state_path()
                    .and_then(|path| path.parent().map(Path::to_owned))
            })
            .unwrap_or_else(|| std::env::temp_dir().join("winFinder"))
            .join("search");
        let ctx = ctx.clone();
        let wake = move || {
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        };
        let engine = if writable {
            Search::new(directory, roots, ocr, wake)
        } else {
            Search::read_only(directory, roots, ocr, wake)
        };
        Self {
            engine,
            files: Window::default(),
            content: Window::default(),
            mail: Window {
                mail: true,
                ..Window::default()
            },
            clipboard: None,
            preview: None,
            preview_id: 0,
            preview_bytes: None,
            notice: None,
            #[cfg(all(windows, feature = "portable-windows"))]
            ocr_paused,
        }
    }

    pub fn open_files(&mut self) {
        self.files.open = true;
        self.files.focus = true;
    }

    pub fn open_content(&mut self) {
        self.content.open = true;
        self.content.focus = true;
    }

    pub fn open_mail(&mut self) {
        self.mail.open = true;
        self.mail.focus = true;
    }

    pub fn set_roots(&mut self, roots: &[PathBuf]) {
        self.engine.set_roots(roots.to_vec());
        for window in [&mut self.files, &mut self.content, &mut self.mail] {
            window.offset = 0;
            window.clear_results();
        }
        self.send_files();
        self.send_content();
        self.send_mail();
    }

    fn send_files(&mut self) {
        self.files.id += 1;
        if self.files.open {
            self.engine.query_names_ordered(
                self.files.id,
                self.files.query.clone(),
                self.files.name_mode,
                self.files.offset,
                self.files.order,
            );
        }
    }

    fn send_content(&mut self) {
        self.content.id += 1;
        if self.content.open {
            self.engine.query_content_ordered(
                self.content.id,
                self.content.query.clone(),
                self.content.offset,
                self.content.order,
            );
        }
    }

    fn send_mail(&mut self) {
        self.mail.id += 1;
        if self.mail.open {
            self.engine
                .query_mail(self.mail.id, self.mail.query.clone(), self.mail.offset);
        }
    }

    pub(crate) fn step_preview(
        &mut self,
        origin: &mut SearchPreviewOrigin,
        steps: &[crate::preview_navigation::Direction],
    ) -> Option<PreviewTarget> {
        let window = match origin.list {
            SearchPreviewList::Files => &mut self.files,
            SearchPreviewList::Content => &mut self.content,
        };
        window.step_preview(origin, steps)
    }

    pub fn request_pst_preview(&mut self, location: Location, query: String) {
        self.preview_id += 1;
        self.preview = None;
        self.preview_bytes = Some(32_768);
        self.notice = None;
        self.engine.preview(self.preview_id, location, query);
    }

    pub fn close_pst_preview(&mut self) {
        self.preview_id += 1;
        self.preview = None;
        self.preview_bytes = None;
        self.notice = None;
        self.engine.cancel_preview(self.preview_id);
    }

    pub fn show(&mut self, ctx: &egui::Context, have_roots: bool, opening: bool) -> Vec<Action> {
        let mut actions = Vec::new();
        let generation = self.engine.generation();
        for event in self.engine.events() {
            match event {
                Event::Files(scope, id, results) if scope == generation && id == self.files.id => {
                    self.files.set_results(results);
                }
                Event::Content(scope, id, results)
                    if scope == generation && id == self.content.id =>
                {
                    match results {
                        Ok(results) => {
                            self.content.set_results(results);
                            self.content.error = None;
                        }
                        Err(err) => {
                            self.content.clear_results();
                            self.content.error = Some(format!("검색식을 확인하세요. {err}"));
                        }
                    }
                }
                Event::Mail(scope, id, results) if scope == generation && id == self.mail.id => {
                    match results {
                        Ok(results) => {
                            self.mail.set_results(results);
                            self.mail.error = None;
                        }
                        Err(error) => {
                            self.mail.clear_results();
                            self.mail.error = Some(error);
                        }
                    }
                }
                Event::Preview(scope, id, result)
                    if scope == generation && id == self.preview_id =>
                {
                    self.preview = Some(result);
                }
                Event::Saved(result) => {
                    let message = result.map_or_else(
                        |err| format!("첨부파일 저장 실패 · {err}"),
                        |()| "첨부파일을 저장했습니다".to_owned(),
                    );
                    self.notice = Some(message.clone());
                    actions.push(Action::Status(message));
                }
                _ => {}
            }
        }

        let [files, content] = self.engine.revisions();
        let files_revision = [files, 0];
        if self.files.open && (self.files.revision != files_revision || self.files.focus) {
            self.files.revision = files_revision;
            self.send_files();
        }
        let content_revision = [files, content];
        if self.content.open && (self.content.revision != content_revision || self.content.focus) {
            self.content.revision = content_revision;
            self.send_content();
        }

        let mail_revision = [0, self.engine.mail_revision()];
        if self.mail.open && (self.mail.revision != mail_revision || self.mail.focus) {
            self.mail.revision = mail_revision;
            self.send_mail();
        }

        let status = self.engine.status();
        let mail_status = self.engine.mail_status();
        let clipboard = &mut self.clipboard;
        let mut copy_folder = |path: &Path| write_clipboard_path(clipboard, path).is_ok();
        let mut changed = false;
        show_window(
            ctx,
            FILES,
            "파일 검색",
            &mut self.files,
            opening,
            |ui, window, focus| {
                changed = show_search(
                    ui,
                    window,
                    focus,
                    SearchView {
                        status: &status,
                        have_roots,
                        content: false,
                    },
                    &mut actions,
                    |_| {},
                    &mut copy_folder,
                );
            },
        );
        let files_changed = changed;
        let mut changed = false;
        #[cfg(all(windows, feature = "portable-windows"))]
        let ocr_paused = &self.ocr_paused;
        show_window(
            ctx,
            CONTENT,
            "문서 내용 검색",
            &mut self.content,
            opening,
            |ui, window, focus| {
                changed = show_search(
                    ui,
                    window,
                    focus,
                    SearchView {
                        status: &status,
                        have_roots,
                        content: true,
                    },
                    &mut actions,
                    |_ui| {
                        #[cfg(all(windows, feature = "portable-windows"))]
                        {
                            let paused = ocr_paused.load(Ordering::Relaxed);
                            if _ui
                                .small_button(if paused {
                                    "OCR 재개"
                                } else {
                                    "OCR 일시정지"
                                })
                                .clicked()
                            {
                                ocr_paused.store(!paused, Ordering::Relaxed);
                            }
                        }
                    },
                    &mut copy_folder,
                );
            },
        );
        let content_changed = changed;
        let mut mail_changed = false;
        show_window(
            ctx,
            MAIL,
            "메일 검색",
            &mut self.mail,
            opening,
            |ui, window, focus| {
                mail_changed = show_search(
                    ui,
                    window,
                    focus,
                    SearchView {
                        status: &status,
                        have_roots,
                        content: false,
                    },
                    &mut actions,
                    |ui| {
                        if have_roots {
                            ui.horizontal_wrapped(|ui| {
                                if let Some(path) = &mail_status.current {
                                    ui.spinner();
                                    ui.label("메일 색인 중")
                                        .on_hover_text(path.display().to_string());
                                }
                                ui.label(format!(
                                    "PST {}/{} · 메일 {}통",
                                    mail_status.completed,
                                    mail_status.archives,
                                    mail_status.messages
                                ));
                                if mail_status.waiting != 0 {
                                    ui.label(format!("잠금 해제 대기 {}개", mail_status.waiting));
                                }
                                if mail_status.skipped != 0 {
                                    ui.label(format!("건너뜀 {}개", mail_status.skipped));
                                }
                                if let Some(error) = &mail_status.error {
                                    ui.colored_label(ui.visuals().error_fg_color, "메일 색인 오류")
                                        .on_hover_text(error);
                                }
                            });
                        }
                    },
                    &mut copy_folder,
                );
            },
        );
        if files_changed {
            self.send_files();
        }
        if content_changed {
            self.send_content();
        }
        if mail_changed {
            self.send_mail();
        }
        actions
    }

    pub fn show_pst_preview(&mut self, ui: &mut egui::Ui, location: &Location) {
        if let Some(notice) = &self.notice {
            ui.label(notice);
        }
        let mut save = None;
        egui::ScrollArea::vertical()
            .id_salt("pst-preview")
            .auto_shrink([false, false])
            .show(ui, |ui| match &self.preview {
                Some(Ok(preview)) => {
                    if !preview.attachments.is_empty() {
                        ui.strong("첨부파일");
                        for (id, name) in &preview.attachments {
                            let ranges = preview
                                .attachment_highlights
                                .get(id)
                                .map_or(&[][..], Vec::as_slice);
                            let label = highlight(ui, &format!("{name} 저장"), ranges);
                            if ui.button(label).clicked() {
                                save = Some((*id, name.clone()));
                            }
                        }
                        ui.separator();
                    }
                    if let Some(bytes) = self.preview_bytes {
                        if preview.snippet.is_some() && ui.small_button("일치 구절 보기").clicked()
                        {
                            self.preview_bytes = None;
                        }
                        let end = preview
                            .text
                            .floor_char_boundary(preview.text.len().min(bytes));
                        let body = highlight(ui, &preview.text[..end], &preview.highlights);
                        ui.add(egui::Label::new(body).selectable(true));
                        if end < preview.text.len() && ui.button("본문 더 보기").clicked() {
                            self.preview_bytes = Some(bytes + 32_768);
                        }
                    } else if let Some((text, ranges)) = &preview.snippet {
                        if ui.small_button("본문 전체 보기").clicked() {
                            self.preview_bytes = Some(32_768);
                        }
                        ui.add(egui::Label::new(highlight(ui, text, ranges)).selectable(true));
                    }
                }
                Some(Err(error)) => {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                None => {
                    crate::loading::loading_bar(ui, Some(("미리보기 로딩 중…", None)));
                }
            });
        if let Some((id, name)) = save {
            self.save(location.clone(), id, &name);
        }
    }

    #[cfg(windows)]
    fn save(&mut self, location: Location, id: u32, name: &str) {
        let safe_name = Path::new(name)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("attachment");
        if let Some(destination) = rfd::FileDialog::new().set_file_name(safe_name).save_file() {
            self.notice = Some("첨부파일을 저장하는 중입니다".to_owned());
            self.engine.save_attachment(location, id, destination);
        }
    }

    #[cfg(not(windows))]
    fn save(&mut self, _location: Location, _id: u32, _name: &str) {
        self.notice = Some("첨부파일 저장은 Windows에서 사용할 수 있습니다".to_owned());
    }
}

fn show_window(
    ctx: &egui::Context,
    key: &str,
    title: &str,
    window: &mut Window,
    opening: bool,
    mut show: impl FnMut(&mut egui::Ui, &mut Window, bool),
) {
    if !window.open {
        return;
    }
    let focus = std::mem::take(&mut window.focus);
    let id = egui::ViewportId::from_hash_of(key);
    ctx.show_viewport_immediate(
        id,
        egui::ViewportBuilder::default()
            .with_title(format!("winFinder · {title}"))
            .with_inner_size([850.0, 550.0])
            .with_min_inner_size([520.0, 290.0])
            .with_resizable(true)
            .with_taskbar(true),
        |ui, class| {
            if ui.input(|input| input.viewport().close_requested())
                || (!window.ime_composing
                    && ui.input_mut(|input| {
                        input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                    }))
            {
                window.open = false;
                window.ime_composing = false;
                return;
            }
            if focus && class != egui::ViewportClass::EmbeddedWindow {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let mut show = |ui: &mut egui::Ui| {
                ui.push_id(key, |ui| show(ui, window, focus));
            };
            if class == egui::ViewportClass::EmbeddedWindow {
                show(ui);
            } else {
                egui::CentralPanel::default().show(ui, show);
            }
            if opening {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Progress);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            }
        },
    );
}

struct SearchView<'a> {
    status: &'a Status,
    have_roots: bool,
    content: bool,
}

fn show_search(
    ui: &mut egui::Ui,
    window: &mut Window,
    focus: bool,
    view: SearchView<'_>,
    actions: &mut Vec<Action>,
    toolbar: impl FnOnce(&mut egui::Ui),
    copy_folder: &mut impl FnMut(&Path) -> bool,
) -> bool {
    let query_id = ui.scope_id().with("search-query");
    let list_id = ui.scope_id().with("search-result-list");
    let previous_mode = window.name_mode;
    if !window.mail && !view.content {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut window.name_mode, NameSearchMode::FileName, "파일명");
            ui.selectable_value(&mut window.name_mode, NameSearchMode::FolderName, "폴더명");
            ui.selectable_value(&mut window.name_mode, NameSearchMode::FullPath, "전체 경로");
        });
    }
    let mode_changed = window.name_mode != previous_mode;
    if focus || mode_changed {
        ui.memory_mut(|memory| memory.request_focus(query_id));
    }
    if ui.memory(|memory| memory.has_focus(query_id)) {
        ui.input_mut(crate::app::route_text_clipboard);
    }
    let (movement, preview) = result_keys(ui, window, query_id, list_id);
    let edit = ui.add(
        egui::TextEdit::singleline(&mut window.query)
            .id(query_id)
            .desired_width(f32::INFINITY)
            .hint_text(if window.mail {
                "발신자·수신자·제목·본문·첨부"
            } else if view.content {
                "문서 내용"
            } else {
                match window.name_mode {
                    NameSearchMode::FileName => "파일명 · ext:pdf;xlsx",
                    NameSearchMode::FolderName => "폴더명",
                    NameSearchMode::FullPath => {
                        "파일명·폴더명·경로 · ext:pdf;xlsx · folder: · file:"
                    }
                }
            }),
    );
    let query_changed = edit.changed() || mode_changed;
    if query_changed {
        window.offset = 0;
        window.error = None;
        window.clear_results();
    }
    let page_changed = status_line(ui, view.status, window, view.have_roots, view.content);
    if page_changed {
        window.clear_results();
    }
    toolbar(ui);
    if let Some(error) = &window.error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }
    ui.separator();

    if movement != 0 && !window.results.hits.is_empty() {
        window.move_selection(movement);
        ui.memory_mut(|memory| memory.request_focus(list_id));
    }
    if preview
        && let Some(hit) = window
            .selected
            .and_then(|index| window.results.hits.get(index))
    {
        if hit.is_dir {
            actions.push(Action::Properties(hit.location.path.clone()));
        } else if let Some(target) = hit.preview(&window.query) {
            if window.mail {
                actions.push(Action::ReadMail(target));
            } else {
                let origin = SearchPreviewOrigin {
                    list: if view.content {
                        SearchPreviewList::Content
                    } else {
                        SearchPreviewList::Files
                    },
                    name_mode: window.name_mode,
                    query: window.query.clone(),
                    offset: window.offset,
                    location: hit.location.clone(),
                };
                actions.push(Action::Preview(target, origin));
            }
        }
    }
    let reveal_selection = std::mem::take(&mut window.reveal_selection) || movement != 0;
    let sort_changed = show_results(ui, window, list_id, reveal_selection, actions, copy_folder);
    query_changed || page_changed || sort_changed
}

fn result_keys(
    ui: &egui::Ui,
    window: &mut Window,
    query_id: egui::Id,
    list_id: egui::Id,
) -> (isize, bool) {
    let (query_focused, list_focused) =
        ui.memory(|memory| (memory.has_focus(query_id), memory.has_focus(list_id)));
    if !query_focused {
        window.ime_composing = false;
    }
    ui.input_mut(|input| {
        let mut typing = false;
        let mut ime_input = window.ime_composing;
        if query_focused {
            for event in &input.events {
                match event {
                    egui::Event::Ime(event) => {
                        match event {
                            egui::ImeEvent::Preedit { text, .. } => {
                                window.ime_composing = !text.is_empty()
                            }
                            egui::ImeEvent::Commit(_) => window.ime_composing = false,
                            _ => {}
                        }
                        ime_input = true;
                    }
                    egui::Event::Text(_) | egui::Event::Paste(_) => typing = true,
                    _ => {}
                }
            }
        }
        if ime_input {
            // Windows handles these keys in the IME before egui receives them. Leaving
            // them in the text widget can move the cursor out of the preedit range.
            input.events.retain(|event| {
                !matches!(
                    event,
                    egui::Event::Key {
                        key: egui::Key::ArrowDown | egui::Key::ArrowUp | egui::Key::Space,
                        ..
                    }
                )
            });
            return (0, false);
        }
        if !input.focused
            || typing
            || window.results.hits.is_empty()
            || (!query_focused && !list_focused)
        {
            return (0, false);
        }
        let mut movement = 0;
        let mut preview = false;
        input.events.retain(|event| {
            let egui::Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            if !modifiers.is_none() {
                return true;
            }
            match key {
                egui::Key::ArrowDown => movement += 1,
                egui::Key::ArrowUp => movement -= 1,
                egui::Key::Enter if list_focused && window.mail => preview |= !repeat,
                egui::Key::Space if list_focused && !window.mail => preview |= !repeat,
                _ => return true,
            }
            false
        });
        (movement, preview)
    })
}

fn show_results(
    ui: &mut egui::Ui,
    window: &mut Window,
    list_id: egui::Id,
    reveal_selection: bool,
    actions: &mut Vec<Action>,
    copy_folder: &mut impl FnMut(&Path) -> bool,
) -> bool {
    use egui::{Rect, Sense, pos2, vec2};
    let now = ui.input(|input| input.time);
    if let Some(feedback) = &window.copy_feedback {
        if feedback.until <= now {
            window.copy_feedback = None;
        } else {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(feedback.until - now));
        }
    }
    ui.spacing_mut().scroll.floating = false;
    let scrollbar = ui.spacing().scroll.allocated_width();
    let right_edge = ui.available_rect_before_wrap().right() - scrollbar;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut widths = if window.mail {
        MAIL_WIDTHS
    } else {
        COLUMN_WIDTHS
    };
    for (width, chosen) in widths.iter_mut().zip(window.widths) {
        if let Some(chosen) = chosen {
            *width = chosen;
        }
    }
    if !window.mail && window.widths[4].is_none() {
        widths[4] = widths[4].max(window.automatic_folder_width(ui, &font) + 2.0 * TEXT_PADDING);
    }
    let copy_width = if window.mail { 0.0 } else { COPY_COLUMN };
    let width = widths.iter().sum::<f32>() + copy_width + scrollbar;
    let mut scroll = egui::ScrollArea::both()
        .id_salt("search-results")
        .content_margin(0.0)
        .auto_shrink([false, false])
        .animated(false);
    if std::mem::take(&mut window.reset_scroll) {
        scroll = scroll.scroll_offset(egui::Vec2::ZERO);
    }
    let sort = scroll
        .show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            let visible = viewport.translate(origin.to_vec2());
            let count = window.results.hits.len();
            ui.set_min_size(vec2(
                width.max(visible.width()),
                HEADER_HEIGHT + count as f32 * ROW_HEIGHT,
            ));

            let copy_right = visible.right().min(right_edge);
            let copy_left = copy_right - copy_width;
            let header =
                Rect::from_min_max(visible.min, pos2(copy_right, visible.top() + HEADER_HEIGHT));
            let body = Rect::from_min_max(
                pos2(visible.left(), header.bottom()),
                pos2(copy_right, visible.bottom()),
            );
            let list_rect = Rect::from_min_max(body.min, pos2(copy_left, body.bottom()));
            let mut edges = [origin.x; HEADERS.len() + 1];
            for (index, width) in widths.into_iter().enumerate() {
                edges[index + 1] = edges[index] + width;
            }
            let columns = &edges;
            let header_clip = Rect::from_min_max(header.min, pos2(copy_left, header.bottom()));
            let sort = table_header(ui, window, list_id, columns, header, header_clip);
            if count == 0 || !body.is_positive() {
                return sort;
            }
            ui.interact(list_rect, list_id, Sense::focusable_noninteractive());
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    list_id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });

            if reveal_selection && let Some(index) = window.selected {
                let y = origin.y + HEADER_HEIGHT + index as f32 * ROW_HEIGHT;
                if y < body.top() || y + ROW_HEIGHT > body.bottom() {
                    let center_x = list_rect.center().x;
                    let top = if y < body.top() { y - HEADER_HEIGHT } else { y };
                    ui.scroll_to_rect(
                        Rect::from_min_max(pos2(center_x, top), pos2(center_x, y + ROW_HEIGHT)),
                        None,
                    );
                    ui.ctx().request_repaint();
                }
            }

            let first = (viewport.top() / ROW_HEIGHT).floor().max(0.0) as usize;
            let end = (((viewport.bottom() - HEADER_HEIGHT) / ROW_HEIGHT)
                .ceil()
                .max(0.0) as usize)
                .min(count);
            let body_painter = ui.painter().with_clip_rect(body);
            for index in first..end {
                let hit = &window.results.hits[index];
                let y = origin.y + HEADER_HEIGHT + index as f32 * ROW_HEIGHT;
                let row =
                    Rect::from_min_max(pos2(body.left(), y), pos2(copy_right, y + ROW_HEIGHT));
                let text_rect = Rect::from_min_max(row.min, pos2(copy_left, row.bottom()));
                let visible_text = text_rect.intersect(list_rect);
                let response = ui.interact(visible_text, list_id.with(index), Sense::CLICK);
                if response.clicked() {
                    window.selected = Some(index);
                    ui.memory_mut(|memory| memory.request_focus(list_id));
                    if window.mail
                        && let Some(target) = hit.preview(&window.query)
                    {
                        actions.push(Action::ReadMail(target));
                    }
                }
                if response.double_clicked() && hit.location.node.is_none() {
                    let path = hit.location.path.clone();
                    actions.push(if hit.is_dir {
                        Action::Navigate(path)
                    } else {
                        Action::Open(path)
                    });
                }
                let selected = window.selected == Some(index);
                let visuals = ui.style().interact_selectable(&response, selected);
                if selected || response.hovered() {
                    body_painter.rect_filled(row, 3.0, visuals.bg_fill);
                }
                let color = if selected {
                    visuals.text_color()
                } else {
                    ui.visuals().text_color()
                };
                let mut hovered_status = None;
                for (column, value) in hit.cells.iter().enumerate() {
                    let cell = Rect::from_min_max(
                        pos2(columns[column], y),
                        pos2(columns[column + 1], row.bottom()),
                    );
                    let clip = cell.intersect(visible_text);
                    if !clip.is_positive() {
                        continue;
                    }
                    if !window.mail && column == STATUS_COLUMN {
                        if let Some(status) = hit.status {
                            crate::app::draw_one_drive_marker(
                                &body_painter.with_clip_rect(clip),
                                cell.center(),
                                status,
                            );
                            if ui.rect_contains_pointer(clip) {
                                hovered_status = Some(crate::app::one_drive_visual(status).1);
                            }
                        }
                    } else {
                        paint_cell(&body_painter, cell, clip, value, &font, color);
                    }
                }
                response.on_hover_text(hovered_status.map_or_else(
                    || hit.location.path.to_string_lossy(),
                    std::borrow::Cow::Borrowed,
                ));

                if !window.mail
                    && let Some(folder) = hit.copy_folder()
                {
                    let rect = Rect::from_center_size(
                        pos2(copy_right - COPY_COLUMN * 0.5, row.center().y),
                        vec2(26.0, 22.0),
                    );
                    let mark = window
                        .copy_feedback
                        .as_ref()
                        .filter(|feedback| feedback.location == hit.location)
                        .map(|feedback| feedback.mark);
                    if copy_button(
                        ui,
                        &body_painter,
                        rect,
                        body,
                        list_id.with(("copy", index)),
                        mark,
                    )
                    .clicked()
                    {
                        let mark = if copy_folder(folder) {
                            CopyMark::Complete
                        } else {
                            CopyMark::Failed
                        };
                        window.copy_feedback = Some(CopyFeedback {
                            location: hit.location.clone(),
                            mark,
                            until: now + COPY_FEEDBACK_DURATION.as_secs_f64(),
                        });
                        ui.ctx().request_repaint();
                    }
                }
            }
            sort
        })
        .inner;
    if let Some(column) = sort {
        window.sort_by(column);
    }
    sort.is_some()
}

fn table_header(
    ui: &egui::Ui,
    window: &mut Window,
    id: egui::Id,
    edges: &[f32; HEADERS.len() + 1],
    header: egui::Rect,
    clip: egui::Rect,
) -> Option<ResultColumn> {
    use egui::{Rect, Sense, Stroke, pos2};
    let visuals = ui.visuals();
    let painter = ui.painter().with_clip_rect(header);
    let font = egui::TextStyle::Button.resolve(ui.style());
    painter.rect_filled(header, 0.0, visuals.widgets.noninteractive.bg_fill);
    painter.hline(
        header.x_range(),
        header.bottom(),
        visuals.widgets.noninteractive.bg_stroke,
    );
    let mut sort = None;
    for (index, (column, label)) in HEADERS.into_iter().enumerate() {
        let label = if window.mail {
            MAIL_HEADERS[index]
        } else {
            label
        };
        let cell = Rect::from_min_max(
            pos2(edges[index], header.top()),
            pos2(edges[index + 1], header.bottom()),
        );
        let divider = cell.right();
        let grip = Rect::from_min_max(
            pos2(divider - 5.0, header.top()),
            pos2(divider + 5.0, header.bottom()),
        )
        .intersect(clip);
        let button = Rect::from_min_max(
            pos2(cell.left() + 5.0, header.top()),
            pos2(divider - 5.0, header.bottom()),
        )
        .intersect(clip);
        if button.is_positive() {
            if !window.mail {
                let response = ui.interact(button, id.with(("sort", index)), Sense::click());
                if response.clicked() {
                    sort = Some(column);
                }
                if response.hovered() {
                    painter.rect_filled(button, 2.0, visuals.widgets.hovered.bg_fill);
                }
            }
            let caption = window
                .order
                .filter(|order| order.column == column)
                .map_or_else(
                    || label.to_owned(),
                    |order| format!("{label} {}", if order.descending { "▼" } else { "▲" }),
                );
            paint_cell(
                &painter,
                cell,
                button,
                &caption,
                &font,
                visuals.text_color(),
            );
        }
        if grip.is_positive() {
            let handle = ui
                .interact(grip, id.with(("column-width", index)), Sense::DRAG)
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if handle.drag_started() {
                window.resize_start = Some(cell.width());
            }
            if let Some(delta) = handle.total_drag_delta() {
                let start = window.resize_start.unwrap_or(cell.width());
                window.widths[index] = Some((start + delta.x).max(52.0));
            }
            if handle.drag_stopped() {
                window.resize_start = None;
            }
            let grid = if handle.hovered() || handle.dragged() {
                visuals.selection.stroke.color
            } else {
                visuals.widgets.noninteractive.bg_stroke.color
            };
            painter
                .with_clip_rect(clip)
                .vline(divider, header.y_range(), Stroke::new(1.0, grid));
        }
    }
    sort
}

fn paint_cell(
    painter: &egui::Painter,
    bounds: egui::Rect,
    clip: egui::Rect,
    label: &str,
    font: &egui::FontId,
    color: egui::Color32,
) {
    let galley = painter.layout_no_wrap(label.to_owned(), font.clone(), egui::Color32::PLACEHOLDER);
    painter.with_clip_rect(clip).galley(
        egui::pos2(
            bounds.left() + TEXT_PADDING,
            bounds.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
}

fn copy_button(
    ui: &egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    clip: egui::Rect,
    id: egui::Id,
    mark: Option<CopyMark>,
) -> egui::Response {
    use egui::{Rect, Sense, Stroke, StrokeKind, pos2, vec2};
    let response = ui.interact(rect.intersect(clip), id, Sense::CLICK);
    let label = if mark == Some(CopyMark::Complete) {
        "폴더 경로 복사 완료"
    } else {
        "폴더 경로 복사"
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let visuals = ui.style().interact(&response);
    if response.hovered() || response.is_pointer_button_down_on() {
        painter.rect_filled(rect, 3.0, visuals.bg_fill);
    }
    let center = rect.center();
    if mark == Some(CopyMark::Complete) {
        painter.add(egui::Shape::line(
            vec![
                center + vec2(-5.0, 0.0),
                center + vec2(-1.5, 3.5),
                center + vec2(5.0, -3.0),
            ],
            Stroke::new(1.7, visuals.fg_stroke.color),
        ));
        return response.on_hover_text("폴더 경로 복사");
    }
    let stroke = Stroke::new(1.3, visuals.fg_stroke.color);
    let front = Rect::from_center_size(center + vec2(2.0, 2.0), vec2(13.0, 9.0));
    painter.rect_stroke(front, 1.0, stroke, StrokeKind::Inside);
    let corner = front.left_top() - vec2(3.0, 3.0);
    painter.line_segment([corner, pos2(corner.x, front.bottom() - 3.0)], stroke);
    painter.line_segment([corner, corner + vec2(6.0, 0.0)], stroke);
    painter.line_segment([corner + vec2(6.0, 0.0), corner + vec2(8.0, 3.0)], stroke);
    response.on_hover_text(if mark == Some(CopyMark::Failed) {
        "폴더 경로를 복사하지 못했습니다"
    } else {
        "폴더 경로 복사"
    })
}

fn write_clipboard_path(
    clipboard: &mut Option<arboard::Clipboard>,
    path: &Path,
) -> Result<(), arboard::Error> {
    let clipboard = match clipboard {
        Some(clipboard) => clipboard,
        None => clipboard.insert(arboard::Clipboard::new()?),
    };
    clipboard.set_text(path.to_string_lossy())
}

fn status_line(
    ui: &mut egui::Ui,
    status: &Status,
    window: &mut Window,
    roots: bool,
    content: bool,
) -> bool {
    let previous_offset = window.offset;
    let results = &window.results;
    ui.horizontal_wrapped(|ui| {
        if !roots {
            ui.label("메인 창에서 검색 폴더를 추가하세요.");
            return;
        }
        if results.total > RESULT_PAGE_SIZE || previous_offset != 0 {
            if !results.hits.is_empty() {
                ui.label(format!(
                    "{}–{} / {}개",
                    previous_offset + 1,
                    previous_offset + results.hits.len(),
                    results.total
                ));
            } else {
                ui.label(format!("결과 {}개", results.total));
            }
            if ui
                .add_enabled(previous_offset != 0, egui::Button::new("이전").small())
                .clicked()
            {
                window.offset = previous_offset.saturating_sub(RESULT_PAGE_SIZE);
            }
            let next = previous_offset.saturating_add(RESULT_PAGE_SIZE);
            if ui
                .add_enabled(next < results.total, egui::Button::new("다음").small())
                .clicked()
            {
                window.offset = next;
            }
        } else {
            ui.label(format!("결과 {}개", results.total));
        }
        if content && status.indexing {
            ui.spinner();
            ui.label(format!("본문 색인 중 {}/{}", status.done, status.pending));
        } else if status.scanning {
            ui.spinner();
            ui.label("폴더 읽는 중");
        } else if !content && !window.mail {
            ui.label(format!("색인 {}개", status.entries));
        }
        let unreadable = status.unreadable + if content { status.skipped } else { 0 };
        if unreadable > 0 {
            ui.label(format!("건너뜀 {unreadable}개"));
        }
        if let Some(error) = &status.watch_error {
            ui.colored_label(ui.visuals().error_fg_color, "폴더 변경 감시 오류")
                .on_hover_text(error);
        }
        if let Some(error) = &status.access_log_error {
            ui.colored_label(ui.visuals().error_fg_color, "접근 오류 로그 저장 실패")
                .on_hover_text(error);
        }
        if content && let Some(error) = &status.content_error {
            ui.colored_label(ui.visuals().error_fg_color, "본문 색인 오류")
                .on_hover_text(error);
        }
    });
    window.offset != previous_offset
}

fn highlight(
    ui: &egui::Ui,
    text: &str,
    ranges: &[std::ops::Range<usize>],
) -> egui::text::LayoutJob {
    use egui::text::{LayoutJob, TextFormat};
    let format = TextFormat::simple(
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    let mut highlighted = format.clone();
    highlighted.background = egui::Color32::YELLOW;
    highlighted.color = egui::Color32::BLACK;
    let mut job = LayoutJob::default();
    let mut end = 0;
    for range in ranges.iter().take_while(|range| range.start < text.len()) {
        let stop = range.end.min(text.len());
        if range.start < end || text.get(range.start..stop).is_none() {
            continue;
        }
        job.append(&text[end..range.start], 0.0, format.clone());
        job.append(&text[range.start..stop], 0.0, highlighted.clone());
        end = stop;
    }
    job.append(&text[end..], 0.0, format);
    job
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Key, Modifiers, Rect, pos2, vec2};

    fn results(count: usize) -> Results<FileHit> {
        let root = std::env::temp_dir().join("long folder ".repeat(20));
        Results {
            hits: (0..count)
                .map(|index| FileHit {
                    path: root.join(format!("document-{index}.txt")),
                    is_dir: false,
                    metadata: HitMetadata::default(),
                })
                .collect(),
            total: count,
        }
    }

    fn key(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn header_click_toggles_the_global_order_and_drag_changes_only_its_column() {
        let ctx = egui::Context::default();
        let mut window = Window {
            offset: RESULT_PAGE_SIZE,
            ..Default::default()
        };
        window.set_results(results(60));
        let render = |window: &mut Window, events| {
            let mut rects = [Rect::NOTHING; 2];
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(850.0, 550.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let list = ui.scope_id().with("search-result-list");
                        show_search(
                            ui,
                            window,
                            false,
                            SearchView {
                                status: &Status::default(),
                                have_roots: true,
                                content: false,
                            },
                            &mut Vec::new(),
                            |_| {},
                            &mut |_| true,
                        );
                        for (rect, key) in rects.iter_mut().zip(["sort", "column-width"]) {
                            *rect = ui
                                .ctx()
                                .read_response(list.with((key, 0usize)))
                                .unwrap()
                                .rect;
                        }
                    });
                },
            )
            .drop_without_applying_deltas();
            rects
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let [name, _] = render(&mut window, vec![]);
        let center = name.center();
        for descending in [false, true] {
            render(
                &mut window,
                vec![egui::Event::PointerMoved(center), button(center, true)],
            );
            render(&mut window, vec![button(center, false)]);
            assert_eq!(
                window.order,
                Some(ResultOrder {
                    column: ResultColumn::Name,
                    descending
                })
            );
            assert_eq!(window.offset, 0);
        }
        window.set_results(results(60));
        let [_, handle] = render(&mut window, vec![]);
        let from = handle.center();
        let to = from + vec2(65.0, 0.0);
        render(
            &mut window,
            vec![egui::Event::PointerMoved(from), button(from, true)],
        );
        render(&mut window, vec![egui::Event::PointerMoved(to)]);
        render(&mut window, vec![button(to, false)]);
        assert!(
            window.widths[0].is_some_and(|width| (width - COLUMN_WIDTHS[0] - 65.0).abs() < 2.0),
            "widths after dragging from {from:?} to {to:?} were {:?}",
            window.widths,
        );
        assert_eq!(&window.widths[1..], &[None; 4]);
    }

    fn frame(
        ctx: &egui::Context,
        window: &mut Window,
        focus: bool,
        events: Vec<egui::Event>,
    ) -> (Vec<Action>, egui::Id, Option<Rect>, Option<String>) {
        frame_at(ctx, window, focus, events, None, true)
    }

    fn frame_at(
        ctx: &egui::Context,
        window: &mut Window,
        focus: bool,
        events: Vec<egui::Event>,
        time: Option<f64>,
        succeeds: bool,
    ) -> (Vec<Action>, egui::Id, Option<Rect>, Option<String>) {
        let mut actions = Vec::new();
        let mut scroll = egui::Id::NULL;
        let mut copy = None;
        let mut copied = None;
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 290.0))),
                events,
                time,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    scroll = ui.make_persistent_id(egui::IdSalt::new("search-results"));
                    let copy_id = ui
                        .scope_id()
                        .with("search-result-list")
                        .with(("copy", 0usize));
                    show_search(
                        ui,
                        window,
                        focus,
                        SearchView {
                            status: &Status::default(),
                            have_roots: true,
                            content: false,
                        },
                        &mut actions,
                        |_| {},
                        &mut |path| {
                            copied = Some(path.to_string_lossy().into_owned());
                            succeeds
                        },
                    );
                    copy = ui
                        .ctx()
                        .read_response(copy_id)
                        .map(|response| response.rect);
                });
            },
        );
        output.drop_without_applying_deltas();
        (actions, scroll, copy, copied)
    }

    #[test]
    fn mail_highlight_uses_yellow_background_and_preserves_visible_text() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let job = highlight(ui, "복사 hello    world", &[7..21]);
            assert_eq!(job.text, "복사 hello    world");
            assert_eq!(
                job.sections[0].format.background,
                egui::Color32::TRANSPARENT
            );
            let marked = &job.sections[1];
            assert_eq!(
                &job.text[marked.byte_range.start.0..marked.byte_range.end.0],
                "hello    world"
            );
            assert_eq!(marked.format.background, egui::Color32::YELLOW);
            assert_eq!(marked.format.color, egui::Color32::BLACK);

            let clipped = highlight(ui, "hello", &[0..14]);
            assert!(clipped.sections.iter().any(|section| {
                !section.byte_range.is_empty() && section.format.background == egui::Color32::YELLOW
            }));
            assert_eq!(clipped.text, "hello");
        })
        .drop_without_applying_deltas();
    }

    #[test]
    fn mail_row_click_and_enter_open_the_same_message_and_keep_list_focus() {
        let ctx = egui::Context::default();
        let mut window = Window {
            mail: true,
            ..Window::default()
        };
        window.set_results(Results {
            hits: (1..=2)
                .map(|node| MailHit {
                    location: Location {
                        path: PathBuf::from("archive.pst"),
                        node: Some(node),
                        attachment: None,
                    },
                    from: "sender".to_owned(),
                    to: "recipient".to_owned(),
                    subject: format!("mail {node}"),
                    received: None,
                    sent: None,
                })
                .collect(),
            total: 2,
        });
        let mut row = None;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 290.0))),
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let list = ui.scope_id().with("search-result-list");
                    show_search(
                        ui,
                        &mut window,
                        false,
                        SearchView {
                            status: &Status::default(),
                            have_roots: true,
                            content: false,
                        },
                        &mut Vec::new(),
                        |_| {},
                        &mut |_| false,
                    );
                    row = ui
                        .ctx()
                        .read_response(list.with(1usize))
                        .map(|response| response.rect);
                });
            },
        )
        .drop_without_applying_deltas();
        let pos = row.unwrap().center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        frame(
            &ctx,
            &mut window,
            false,
            vec![egui::Event::PointerMoved(pos), button(true)],
        );
        let (clicked, ..) = frame(&ctx, &mut window, false, vec![button(false)]);
        let (entered, ..) = frame(&ctx, &mut window, false, vec![key(Key::Enter)]);
        assert!(matches!((clicked.as_slice(), entered.as_slice()),
            ([Action::ReadMail(first)], [Action::ReadMail(second)]) if first == second));
        let mut release_enter = key(Key::Enter);
        if let egui::Event::Key { pressed, .. } = &mut release_enter {
            *pressed = false;
        }
        frame(
            &ctx,
            &mut window,
            false,
            vec![release_enter, key(Key::ArrowUp)],
        );
        assert_eq!(window.selected, Some(0));
        let (moved, ..) = frame(&ctx, &mut window, false, vec![key(Key::Enter)]);
        assert!(matches!(moved.as_slice(),
            [Action::ReadMail(PreviewTarget::Pst { location, .. })] if location.node == Some(1)));
    }

    #[test]
    fn preview_navigation_uses_the_original_search_page_and_reveals_the_selected_row() {
        use crate::preview_navigation::Direction::{Next, Previous};

        let mut window = Window {
            open: true,
            query: "document".to_owned(),
            offset: RESULT_PAGE_SIZE,
            ..Default::default()
        };
        let mut hits = results(5);
        hits.hits[1].is_dir = true;
        hits.hits[3].is_dir = true;
        window.set_results(hits);
        let mut origin = SearchPreviewOrigin {
            list: SearchPreviewList::Files,
            name_mode: window.name_mode,
            query: window.query.clone(),
            offset: window.offset,
            location: window.results.hits[0].location.clone(),
        };
        window.selected = Some(4);
        assert!(window.step_preview(&mut origin, &[Previous]).is_none());
        assert!(matches!(
            window.step_preview(&mut origin, &[Next]),
            Some(PreviewTarget::File(path)) if path.ends_with("document-2.txt")
        ));
        assert_eq!(window.selected, Some(2));
        assert!(window.reveal_selection);
        assert!(window.step_preview(&mut origin, &[Next]).is_some());
        assert_eq!(window.selected, Some(4));
        assert!(window.step_preview(&mut origin, &[Next]).is_none());
        window.offset += RESULT_PAGE_SIZE;
        assert!(window.step_preview(&mut origin, &[Previous]).is_none());
        window.offset = origin.offset;
        window.name_mode = NameSearchMode::FullPath;
        assert!(window.step_preview(&mut origin, &[Previous]).is_none());
        window.name_mode = origin.name_mode;
        window.clear_results();
        assert!(window.step_preview(&mut origin, &[Previous]).is_none());
    }

    #[test]
    fn space_opens_properties_for_a_selected_folder_result() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        let mut hits = results(1);
        hits.hits[0].is_dir = true;
        let folder = hits.hits[0].path.clone();
        window.set_results(hits);
        frame(&ctx, &mut window, true, vec![]);
        frame(&ctx, &mut window, false, vec![key(Key::ArrowDown)]);
        let (actions, ..) = frame(&ctx, &mut window, false, vec![key(Key::Space)]);
        assert!(matches!(actions.as_slice(), [Action::Properties(path)] if path == &folder));
    }

    #[test]
    fn results_take_arrow_focus_scroll_and_preview_the_selected_file() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        window.set_results(results(60));
        frame(&ctx, &mut window, true, vec![]);
        frame(&ctx, &mut window, false, vec![]);
        let mut extend = key(Key::ArrowDown);
        if let egui::Event::Key { modifiers, .. } = &mut extend {
            *modifiers = Modifiers::SHIFT;
        }
        frame(&ctx, &mut window, false, vec![extend]);
        assert!(window.selected.is_none());
        frame(&ctx, &mut window, false, vec![key(Key::ArrowDown)]);
        assert_eq!(window.selected, Some(0));
        for index in 1..=24 {
            frame(&ctx, &mut window, false, vec![key(Key::ArrowDown)]);
            assert_eq!(window.selected, Some(index));
        }
        frame(&ctx, &mut window, false, vec![key(Key::ArrowUp)]);
        assert_eq!(window.selected, Some(23));
        let (actions, scroll, _, _) = frame(&ctx, &mut window, false, vec![key(Key::Space)]);
        assert!(
            egui::scroll_area::State::load(&ctx, scroll)
                .unwrap()
                .clamped_offset()
                .y
                > 0.0
        );
        assert!(matches!(
            actions.as_slice(),
            [Action::Preview(PreviewTarget::File(path), _)] if path.ends_with("document-23.txt")
        ));
        frame(&ctx, &mut window, true, vec![]);
        let (actions, ..) = frame(
            &ctx,
            &mut window,
            false,
            vec![key(Key::Space), egui::Event::Text(" ".to_owned())],
        );
        assert!(actions.is_empty());
        assert_eq!(window.query, " ");
    }

    #[test]
    fn copy_column_stays_fixed_as_the_result_path_scrolls() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        window.set_results(results(60));
        frame(&ctx, &mut window, false, vec![]);
        let (_, scroll, before, _) = frame(&ctx, &mut window, false, vec![]);
        let before = before.unwrap().center();
        frame(
            &ctx,
            &mut window,
            false,
            vec![
                egui::Event::PointerMoved(pos2(120.0, before.y)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(-500.0, 0.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        let (_, _, after, _) = frame(&ctx, &mut window, false, vec![]);
        assert!(
            egui::scroll_area::State::load(&ctx, scroll)
                .unwrap()
                .clamped_offset()
                .x
                > 0.0
        );
        let point = after.unwrap().center();
        assert!(
            point.distance(before) < 1.0,
            "copy moved from {before:?} to {point:?}"
        );
        let click = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(
            &ctx,
            &mut window,
            false,
            vec![egui::Event::PointerMoved(point), click(true)],
        );
        let (_, _, _, copied) = frame(&ctx, &mut window, false, vec![click(false)]);
        let expected = window.results.hits[0].location.path.parent().unwrap();
        assert_eq!(copied.as_deref(), expected.to_str());
        assert!(window.selected.is_none());
        let feedback = window.copy_feedback.as_ref().unwrap();
        assert_eq!(feedback.location, window.results.hits[0].location);
        assert_eq!(feedback.mark, CopyMark::Complete);
    }

    #[test]
    fn copy_feedback_follows_the_result_and_expires_after_the_last_click() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        window.set_results(results(2));
        let (_, _, rect, _) = frame_at(&ctx, &mut window, false, vec![], Some(10.0), true);
        let point = rect.unwrap().center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let click = |window: &mut Window, at: f64, succeeds| {
            frame_at(
                &ctx,
                window,
                false,
                vec![egui::Event::PointerMoved(point), pointer(true)],
                Some(at - 0.02),
                succeeds,
            );
            frame_at(
                &ctx,
                window,
                false,
                vec![pointer(false)],
                Some(at),
                succeeds,
            );
        };

        click(&mut window, 10.2, true);
        let first = window.copy_feedback.as_ref().unwrap().until;
        click(&mut window, 10.8, true);
        let second = window.copy_feedback.as_ref().unwrap().until;
        assert!(second > first);

        let mut reordered = results(2);
        reordered.hits.reverse();
        window.set_results(reordered);
        frame_at(&ctx, &mut window, false, vec![], Some(11.9), true);
        let feedback = window.copy_feedback.as_ref().unwrap();
        assert_eq!(feedback.location, window.results.hits[1].location);
        assert_eq!(feedback.mark, CopyMark::Complete);

        frame_at(&ctx, &mut window, false, vec![], Some(12.4), true);
        assert!(window.copy_feedback.is_none());
        click(&mut window, 12.6, false);
        let feedback = window.copy_feedback.as_ref().unwrap();
        assert_eq!(feedback.location, window.results.hits[0].location);
        assert_eq!(feedback.mark, CopyMark::Failed);
    }

    #[test]
    fn ime_composition_keeps_search_focus_and_pst_uses_the_exact_result() {
        let ctx = egui::Context::default();
        let mut window = Window::default();
        let location = Location {
            path: std::env::temp_dir().join("archive.pst"),
            node: Some(24),
            attachment: Some(2),
        };
        let hit = ContentHit {
            location: location.clone(),
            title: "mail — attachment.pdf".into(),
            sender: "sender".into(),
            metadata: HitMetadata::default(),
        };
        let results = || Results {
            hits: vec![hit.clone()],
            total: 1,
        };
        window.set_results(results());
        frame(&ctx, &mut window, true, vec![]);
        frame(&ctx, &mut window, false, vec![]);
        frame(
            &ctx,
            &mut window,
            false,
            vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "가".into(),
                active_range_chars: None,
            })],
        );
        assert!(window.ime_composing);
        window.set_results(results());
        let (actions, ..) = frame(
            &ctx,
            &mut window,
            false,
            vec![key(Key::ArrowDown), key(Key::Space)],
        );
        assert!(window.selected.is_none());
        assert!(actions.is_empty());
        frame(
            &ctx,
            &mut window,
            false,
            vec![
                egui::Event::Key {
                    key: Key::Space,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
                egui::Event::Ime(egui::ImeEvent::Commit("가".into())),
            ],
        );
        assert!(!window.ime_composing);
        window.set_results(results());
        frame(&ctx, &mut window, false, vec![key(Key::ArrowDown)]);
        let (actions, ..) = frame(&ctx, &mut window, false, vec![key(Key::Space)]);
        let target = actions.iter().find_map(|action| match action {
            Action::Preview(target, _) => Some(target),
            _ => None,
        });
        assert!(
            matches!(
                target,
                Some(PreviewTarget::Pst { location: selected, query, .. })
                    if selected == &location && query == "가"
            ),
            "selection {:?}, query {:?}, preview {target:?}",
            window.selected,
            window.query
        );
    }
}
