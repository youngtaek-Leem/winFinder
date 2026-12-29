use crate::archive;
use crate::audio::AudioPlayer;
#[cfg(windows)]
use crate::audio_transfer::{self, Progress as AudioProgress};
use crate::blf_view::BlfView;
use crate::command_completion::CommandInput;
use crate::document_preview::DocumentPreviewWorker;
use crate::drive_tree::DriveTree;
use crate::large_hex::LargeHexView;
use crate::large_text::LargeTextView;
use crate::loading::loading_bar;
use crate::pdf::PdfViewer;
use crate::preview_filter::{PreviewFilter, Source as FilterSource};
use crate::preview_find::TextPanel;
use crate::preview_navigation::{self, Direction as PreviewDirection};
use crate::search_ui::{self, SearchUi};
use crate::video::VideoPlayer;
use eframe::egui::{
    self, Align, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Key, Layout,
    Modifiers, Painter, Rect, Response, RichText, Sense, Stroke, StrokeKind, TextureHandle,
    TextureOptions, Ui, UiBuilder, pos2, vec2,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use winfinder_core::{
    ColumnWidths, Entry, History, LayoutPreset, OneDriveStatus, Selection, SortKey, TabState,
    Theme, ViewMode, list_dir, quick_access, sort_entries,
};
use winfinder_preview::{Preview, format_size};
use winfinder_shell::{ClipboardFiles, DropEvent, DropSite, FileOperation};

const ROW_HEIGHT: f32 = 24.0;
const HEADER_HEIGHT: f32 = 22.0;
const PANE_GAP: f32 = 6.0;
const MIN_PANE_WIDTH: f32 = 220.0;
const MIN_PANE_HEIGHT: f32 = 140.0;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const STATUS_TTL: Duration = Duration::from_secs(4);
const TAB_SCROLLBAR_DELAY: Duration = Duration::from_millis(600);
const TAB_CLOSE_DELAY: Duration = Duration::from_secs(2);
const RENAME_HOLD: Duration = Duration::from_millis(600);
const AUTO_REFRESH: Duration = Duration::from_millis(2000);
const ICON_CELL: egui::Vec2 = egui::Vec2::new(92.0, 82.0);
const TILE_CELL: egui::Vec2 = egui::Vec2::new(170.0, 58.0);

pub struct WinFinderApp {
    panes: Vec<Pane>,
    preset: LayoutPreset,
    split_x: f32,
    split_y: f32,
    active_pane: usize,
    preview: PreviewState,
    pdf: PdfViewer,
    document_preview: DocumentPreviewWorker,
    favorites: Vec<PathBuf>,
    search_folders: Vec<PathBuf>,
    sidebar_splits: [f32; 2],
    search: SearchUi,
    search_tray: bool,
    #[cfg(windows)]
    tray: crate::search_tray::Tray,
    #[cfg(windows)]
    tray_exit: bool,
    drive_tree: DriveTree,
    cm_cache: egui_commonmark::CommonMarkCache,
    status: Option<(String, Instant)>,
    #[cfg(windows)]
    audio_transfer: Option<AudioTransferJob>,
    #[cfg(windows)]
    file_list_focused: bool,
    dirty: bool,
    last_save: Instant,
    window_state: winfinder_core::WindowState,
    tab_scrollbar_window_rows: [f32; 2],
    tab_scrollbar_resize: Option<(f32, f32)>,
    theme: Theme,
    dialog: Option<Dialog>,
    next_tab_id: u64,
    load_tx: Sender<LoadEvent>,
    load_rx: Receiver<LoadEvent>,
    cloud_tx: Sender<CloudJob>,
    cloud_rx: Receiver<CloudEvent>,
    op_tx: Sender<OpResult>,
    op_rx: Receiver<OpResult>,
    archives: archive::Browser,
    clipboard: Option<ClipboardFiles>,
    clipboard_generation: u64,
    clipboard_sequence: u32,
    clipboard_system_owned: bool,
    pending_select: Option<PathBuf>,
    operations: usize,
    launches: Vec<(Instant, Receiver<Result<(), String>>)>,
    last_auto_refresh: Instant,
    drop_hover: Option<DropSite>,
    drop_layout: Arc<Mutex<DropLayout>>,
    drop_rx: Receiver<DropEvent>,
    pending_drag: Option<Vec<PathBuf>>,
    save_enabled: bool,
    thumbnails: ThumbnailStore,
    repaint_ctx: egui::Context,
    preview_tx: Sender<(u64, PathBuf, PreviewFormat)>,
    preview_rx: Receiver<(u64, PathBuf, Preview)>,
}

struct Pane {
    tabs: Vec<Tab>,
    active: usize,
    command: CommandInput,
    tab_scroll: TabScroll,
}

#[derive(Default)]
struct TabScroll {
    content_size: egui::Vec2,
    scrollbar: Option<Rect>,
    hover_since: Option<f64>,
}

struct TabDrag {
    pane_index: usize,
    id: u64,
}

struct Tab {
    id: u64,
    close_hover_since: Option<f64>,
    generation: u64,
    cloud_generation: Arc<AtomicU64>,
    cloud_pending: bool,
    cloud_read_at: Option<Instant>,
    loading: bool,
    history: History,
    entries: Vec<Entry>,
    one_drive_download_pending: bool,
    view: Vec<usize>,
    selection: Selection,
    parent_selected: bool,
    hold_renamed: bool,
    view_mode: ViewMode,
    columns: ColumnWidths,
    show_extensions: bool,
    sort: SortKey,
    sort_desc: bool,
    show_hidden: bool,
    scroll: f32,
    reveal_selection: bool,
    row_pitch: f32,
    loaded: bool,
    error: Option<String>,
    address_editing: bool,
    address_buffer: String,
    address_focus: bool,
    type_query: String,
    type_query_at: Option<Instant>,
    content_rect: Rect,
    hit_rows: Vec<(Rect, PathBuf, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadKind {
    Startup,
    Navigate,
    Back,
    Forward,
    Refresh,
}

struct LoadEvent {
    tab_id: u64,
    generation: u64,
    path: PathBuf,
    kind: LoadKind,
    result: std::io::Result<Vec<Entry>>,
}

struct CloudJob {
    tab_id: u64,
    generation: u64,
    current: std::sync::Weak<AtomicU64>,
    entries: Vec<Entry>,
}

struct CloudEvent {
    tab_id: u64,
    generation: u64,
    entries: Vec<Entry>,
    complete: bool,
}

fn cloud_status_worker(ctx: egui::Context) -> (Sender<CloudJob>, Receiver<CloudEvent>) {
    cloud_status_worker_with(ctx, |entries, cancelled| winfinder_core::enrich_one_drive_status(entries, cancelled))
}

fn cloud_status_worker_with(
    ctx: egui::Context,
    mut enrich: impl FnMut(&mut [Entry], &dyn Fn() -> bool) + Send + 'static,
) -> (Sender<CloudJob>, Receiver<CloudEvent>) {
    let (tx, jobs) = channel::<CloudJob>();
    let (results, rx) = channel();
    std::thread::spawn(move || {
        while let Ok(mut job) = jobs.recv() {
            let cancelled = || job.current.upgrade().is_none_or(|current| current.load(Ordering::Acquire) != job.generation);
            for batch in job.entries.chunks_mut(8) {
                if cancelled() { break; }
                enrich(batch, &cancelled);
                if cancelled() { break; }
                if results.send(CloudEvent { tab_id: job.tab_id, generation: job.generation, entries: batch.to_vec(), complete: false }).is_err() { return; }
                ctx.request_repaint();
            }
            if !cancelled() {
                if results.send(CloudEvent { tab_id: job.tab_id, generation: job.generation, entries: Vec::new(), complete: true }).is_err() { return; }
                ctx.request_repaint();
            }
        }
    });
    (tx, rx)
}

struct OpResult {
    success: bool,
    message: String,
    select: Option<PathBuf>,
    clear_clipboard: Option<(Option<u64>, u32)>,
}

#[derive(Default)]
struct DropLayout {
    pixels_per_point: f32,
    panes: Vec<DropPane>,
}

struct DropPane {
    index: usize,
    bounds: Rect,
    path: PathBuf,
    folders: Vec<(Rect, PathBuf)>,
}

impl DropLayout {
    fn site_at(&self, x: i32, y: i32) -> Option<DropSite> {
        let point = pos2(
            x as f32 / self.pixels_per_point,
            y as f32 / self.pixels_per_point,
        );
        let pane = self.panes.iter().find(|pane| pane.bounds.contains(point))?;
        let path = pane
            .folders
            .iter()
            .find(|(rect, _)| rect.contains(point))
            .map_or(&pane.path, |(_, path)| path);
        Some(DropSite {
            pane: pane.index,
            path: path.clone(),
        })
    }
}

struct ThumbnailEvent {
    path: PathBuf,
    result: Option<(Vec<u8>, u32, u32)>,
}

struct ThumbnailStore {
    textures: HashMap<PathBuf, TextureHandle>,
    pending: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
    tx: Sender<ThumbnailEvent>,
    rx: Receiver<ThumbnailEvent>,
    repaint_ctx: egui::Context,
}

impl ThumbnailStore {
    fn new(repaint_ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        Self {
            textures: HashMap::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            tx,
            rx,
            repaint_ctx,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            self.pending.remove(&event.path);
            match event.result {
                Some((rgba, width, height)) => {
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &rgba,
                    );
                    let texture = ctx.load_texture(
                        format!("thumbnail:{}", event.path.to_string_lossy()),
                        image,
                        TextureOptions::LINEAR,
                    );
                    if self.textures.len() >= 512
                        && let Some(key) = self.textures.keys().next().cloned()
                    {
                        self.textures.remove(&key);
                    }
                    self.textures.insert(event.path, texture);
                }
                None => {
                    if self.failed.len() >= 512 {
                        self.failed.clear();
                    }
                    self.failed.insert(event.path);
                }
            }
            ctx.request_repaint();
        }
    }

    fn texture_for(&mut self, path: &Path) -> Option<TextureHandle> {
        if let Some(texture) = self.textures.get(path) {
            return Some(texture.clone());
        }
        if self.pending.len() >= 4
            || self.pending.contains(path)
            || self.failed.contains(path)
            || !thumbnail_candidate(path)
            || preview_requires_download(path)
        {
            return None;
        }
        self.pending.insert(path.to_path_buf());
        let tx = self.tx.clone();
        let path = path.to_path_buf();
        let repaint = self.repaint_ctx.clone();
        std::thread::spawn(move || {
            let result = if preview_requires_download(&path) {
                None
            } else {
                winfinder_shell::thumbnail(&path, 96)
                    .or_else(|| winfinder_preview::load_thumbnail(&path, 96))
            };
            let _ = tx.send(ThumbnailEvent { path, result });
            repaint.request_repaint();
        });
        None
    }
}

#[cfg(windows)]
fn preview_requires_download(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    // These attributes can be queried without opening or hydrating the file.
    const RECALL_OR_OFFLINE: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.file_attributes() & RECALL_OR_OFFLINE != 0)
}

#[cfg(not(windows))]
fn preview_requires_download(_path: &Path) -> bool {
    false
}

const PREVIEW_ONLINE_ONLY: &str =
    "온라인 전용 파일은 미리볼 수 없습니다. 파일을 로컬에서 사용할 수 있게 한 후 다시 시도하세요.";

fn thumbnail_candidate(path: &Path) -> bool {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_lowercase();
    if matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "avif"
    ) {
        return true;
    }
    cfg!(windows)
        && matches!(
            extension.as_str(),
            "pdf"
                | "mp4"
                | "mkv"
                | "mov"
                | "avi"
                | "webm"
                | "wmv"
                | "m4v"
                | "mpg"
                | "mpeg"
                | "doc"
                | "docx"
                | "xls"
                | "xlsx"
                | "ppt"
                | "pptx"
                | "odt"
                | "ods"
                | "odp"
        )
}

#[derive(Default)]
struct PreviewState {
    generation: u64,
    zoom_steps: i32,
    initial_size: Option<egui::Vec2>,
    initial_position: Option<egui::Pos2>,
    open: bool,
    focus_requested: bool,
    mail_reader: bool,
    search_target: Option<search_ui::PreviewTarget>,
    origin: Option<PreviewOrigin>,
    path: Option<PathBuf>,
    content: Option<Preview>,
    large_text: Option<LargeTextView>,
    text_filter: PreviewFilter,
    find_panel: TextPanel,
    blf: Option<BlfView>,
    large_hex: Option<LargeHexView>,
    texture: Option<TextureHandle>,
    audio: Option<AudioPlayer>,
    wav: crate::wav_preview::WavPreview,
    video: Option<VideoPlayer>,
    video_error: Option<String>,
    format: PreviewFormat,
    shell_pending: bool,
    shell_requested_at: Option<Instant>,
    shell_debounce: bool,
    shell_error: Option<String>,
    shell_close_requested: Arc<AtomicBool>,
    shell_find_requested: Arc<AtomicBool>,
    shell_navigation: Arc<Mutex<Vec<PreviewDirection>>>,
}

enum PreviewOrigin {
    Pane(u64),
    Search(search_ui::SearchPreviewOrigin),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PreviewFormat {
    #[default]
    Automatic,
    Text,
    Hex,
}

fn automatic_preview_uses_internal_reader(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "asc" | "blf" | "d" | "eml" | "hex" | "bin" | "dll" | "exe" | "msg" | "wav"
            )
        })
}

pub(crate) fn route_text_clipboard(input: &mut egui::InputState) {
    if input.focused {
        normalize_text_clipboard_events(&mut input.events, || {
            arboard::Clipboard::new().ok()?.get_text().ok()
        });
    }
}

fn clipboard_shortcut(event: &egui::Event, shortcut: Key) -> bool {
    matches!(event, egui::Event::Key {
        key,
        physical_key,
        pressed: true,
        modifiers,
        ..
    } if (*key == shortcut || *physical_key == Some(shortcut))
        && (modifiers.command || modifiers.ctrl)
        && !modifiers.alt
        && !modifiers.shift)
}

fn normalize_copy_event(events: &mut Vec<egui::Event>) {
    let mut copy_seen = false;
    events.retain_mut(|event| {
        if clipboard_shortcut(event, Key::C) {
            *event = egui::Event::Copy;
        }
        if matches!(event, egui::Event::Copy) {
            return !std::mem::replace(&mut copy_seen, true);
        }
        true
    });
}

fn normalize_text_clipboard_events(
    events: &mut Vec<egui::Event>,
    read_text: impl FnOnce() -> Option<String>,
) {
    normalize_copy_event(events);
    let mut read_text = Some(read_text);
    let mut paste_text = None;
    events.retain_mut(|event| {
        if clipboard_shortcut(event, Key::X) {
            *event = egui::Event::Cut;
        } else if clipboard_shortcut(event, Key::V) {
            if let Some(read_text) = read_text.take() {
                paste_text = read_text()
                    .filter(|text| !text.is_empty())
                    .map(|text| text.replace("\r\n", "\n"));
            }
            let Some(text) = &paste_text else {
                return false;
            };
            *event = egui::Event::Paste(text.clone());
        }
        true
    });
}

impl PreviewFormat {
    fn step(self, direction: i32) -> Self {
        match (self, direction > 0) {
            (Self::Automatic, true) | (Self::Hex, false) => Self::Text,
            (Self::Text, true) | (Self::Automatic, false) => Self::Hex,
            (Self::Hex, true) | (Self::Text, false) => Self::Automatic,
        }
    }
}

fn supports_format_shortcuts(path: &Path) -> bool {
    if automatic_preview_uses_internal_reader(path) {
        return true;
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    !matches!(
        extension.as_str(),
        "pdf"
            | "doc"
            | "docx"
            | "docm"
            | "dot"
            | "dotx"
            | "dotm"
            | "xls"
            | "xlsx"
            | "xlsm"
            | "xlsb"
            | "xlt"
            | "xltx"
            | "xltm"
            | "ppt"
            | "pptx"
            | "pptm"
            | "pps"
            | "ppsx"
            | "ppsm"
            | "pot"
            | "potx"
            | "potm"
            | "vsd"
            | "vsdx"
            | "vsdm"
            | "vss"
            | "vssx"
            | "vssm"
            | "vst"
            | "vstx"
            | "vstm"
            | "vdx"
    ) && !winfinder_shell::preview_handler_available(path)
}

#[cfg(windows)]
enum AudioTransferEvent {
    Progress(AudioProgress),
    Done(Result<PathBuf, String>),
}

#[cfg(windows)]
struct AudioTransferJob {
    updates: Receiver<AudioTransferEvent>,
    progress: AudioProgress,
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioShortcut {
    Encrypt,
    Decrypt,
}

enum Dialog {
    #[cfg(windows)]
    EncryptAudio {
        source: PathBuf,
        estimate: audio_transfer::Estimate,
    },
    Rename {
        path: PathBuf,
        name: String,
        focus_end: bool,
    },
    NewFolder {
        parent: PathBuf,
        name: String,
        focus: bool,
    },
    Delete {
        items: Vec<PathBuf>,
        permanent: bool,
    },
}

enum Action {
    Select(PathBuf),
    ToggleSelect(PathBuf),
    SelectRange(PathBuf, bool),
    Open(PathBuf),
    OpenInNewTab(PathBuf),
    OpenInOtherPane(PathBuf),
    OpenInNewWindow(PathBuf),
    NewTab,
    CloseTab(usize),
    SwitchTab(usize),
    MoveTab {
        id: u64,
        insert_at: usize,
    },
    Navigate(PathBuf),
    StartAddressEdit,
    RunCommand(PathBuf, String),
    SetView(ViewMode),
    SetHidden(bool),
    SetShowExtensions(bool),
    ColumnsChanged,
    SetSort(SortKey),
    SetSortDesc(bool),
    Refresh,
    NewFolder(PathBuf),
    Rename(PathBuf),
    Delete(Vec<PathBuf>, bool),
    Preview(PathBuf),
    CopyPath(Vec<PathBuf>),
    Copy,
    Cut,
    Paste(PathBuf),
    Properties(Vec<PathBuf>),
    OpenWith(PathBuf),
    ShellMenu {
        paths: Vec<PathBuf>,
        background: Option<PathBuf>,
    },
    StartDrag(Vec<PathBuf>),
}

fn parent_entry(path: &Path) -> Entry {
    Entry {
        name: "..".to_string(),
        path: path.to_path_buf(),
        is_dir: true,
        size: 0,
        modified: None,
        created: None,
        accessed: None,
        attributes: 0,
        hidden: false,
        extension: String::new(),
        one_drive: None,
        one_drive_shared: false,
            one_drive_icons: Vec::new(),
    }
}

fn parent_folder<'a>(path: &'a Path, archive_parent: Option<&'a Path>) -> Option<&'a Path> {
    archive_parent
        .or_else(|| path.parent())
        .filter(|parent| !parent.as_os_str().is_empty() && *parent != path)
}

impl Tab {
    fn from_state(state: TabState, id: u64) -> Self {
        let mut selection = Selection::default();
        let stored = if state.selection.is_empty() {
            state.selected.into_iter().collect::<Vec<_>>()
        } else {
            state.selection
        };
        selection.replace(stored, None);
        Self {
            id,
            close_hover_since: None,
            generation: 0,
            cloud_generation: Arc::new(AtomicU64::new(0)),
            cloud_pending: false,
            cloud_read_at: None,
            loading: false,
            history: state.history,
            entries: Vec::new(),
            one_drive_download_pending: false,
            view: Vec::new(),
            selection,
            parent_selected: false,
            hold_renamed: false,
            view_mode: state.view,
            columns: state.columns.normalized(),
            show_extensions: state.show_extensions,
            sort: state.sort,
            sort_desc: state.sort_desc,
            show_hidden: state.show_hidden,
            scroll: state.scroll,
            reveal_selection: false,
            row_pitch: 0.0,
            loaded: false,
            error: None,
            address_editing: false,
            address_buffer: String::new(),
            address_focus: false,
            type_query: String::new(),
            type_query_at: None,
            content_rect: Rect::NOTHING,
            hit_rows: Vec::new(),
        }
    }

    fn to_state(&self) -> TabState {
        TabState {
            history: self.history.clone(),
            sort: self.sort,
            sort_desc: self.sort_desc,
            view: self.view_mode,
            columns: self.columns,
            show_extensions: self.show_extensions,
            show_hidden: self.show_hidden,
            selection: self.selection.paths(),
            selected: self.selection.primary(),
            scroll: self.scroll,
        }
    }

    fn display_name(&self) -> String {
        self.history
            .current()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .or_else(|| {
                self.history
                    .current()
                    .map(|path| path.display().to_string())
            })
            .unwrap_or_else(|| "?".to_string())
    }

    fn apply_entries(&mut self, entries: Vec<Entry>) {
        self.one_drive_download_pending = entries.iter().any(Entry::is_waiting_for_one_drive_download);
        self.entries = entries;
        self.error = None;
        self.loaded = true;
        self.apply_sort();
    }

    fn apply_loaded_entries(&mut self, path: PathBuf, kind: LoadKind, entries: Vec<Entry>) {
        if matches!(kind, LoadKind::Startup | LoadKind::Refresh) {
            self.apply_entries(entries);
            return;
        }

        let child = self
            .history
            .current()
            .filter(|current| current.parent() == Some(path.as_path()))
            .cloned();
        match kind {
            LoadKind::Navigate => self.history.push(path),
            LoadKind::Back => {
                self.history.back();
            }
            LoadKind::Forward => {
                self.history.forward();
            }
            LoadKind::Startup | LoadKind::Refresh => unreachable!(),
        }
        self.scroll = 0.0;
        self.selection_mut().clear();
        self.reveal_selection = false;
        self.apply_entries(entries);
        if let Some(child) = child
            && let Some(entry) = self
                .view
                .iter()
                .map(|&index| &self.entries[index])
                .find(|entry| entry.is_dir && entry.path == child)
        {
            self.selection.select_only(entry.path.clone());
            self.reveal_selection = true;
        }
    }

    fn apply_sort(&mut self) {
        sort_entries(&mut self.entries, self.sort, self.sort_desc);
        self.rebuild_view();
    }

    fn rebuild_view(&mut self) {
        self.view = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| self.show_hidden || !entry.is_hidden())
            .map(|(index, _)| index)
            .collect();
        let visible: BTreeSet<PathBuf> = self
            .view
            .iter()
            .map(|&index| self.entries[index].path.clone())
            .collect();
        self.selection.retain_existing(&visible);
    }

    fn ordered_paths(&self) -> Vec<PathBuf> {
        self.view
            .iter()
            .map(|&index| self.entries[index].path.clone())
            .collect()
    }

    fn focus_index(&self) -> Option<usize> {
        let focus = self.selection.focus()?;
        self.view
            .iter()
            .position(|&index| self.entries[index].path.as_path() == focus)
    }

    fn selection_mut(&mut self) -> &mut Selection {
        self.parent_selected = false;
        &mut self.selection
    }

    fn move_selection(&mut self, delta: isize, extend: bool, has_parent: bool) -> bool {
        let current = self.focus_index();
        if !extend
            && has_parent
            && (self.view.is_empty()
                || (delta < 0 && (self.parent_selected || current == Some(0))))
        {
            // Keep the navigation row outside the selection used for file operations.
            self.selection.clear();
            self.parent_selected = true;
        } else {
            if self.view.is_empty() || (self.parent_selected && delta < 0) {
                return false;
            }
            let last = self.view.len() - 1;
            let next = match current {
                Some(position) => position.saturating_add_signed(delta).min(last),
                None if delta > 0 => 0,
                None => last,
            };
            if extend {
                let ordered = self.ordered_paths();
                self.selection_mut().select_range(&ordered, next, false);
            } else {
                let path = self.entries[self.view[next]].path.clone();
                self.selection_mut().select_only(path);
            }
        }
        self.reveal_selection = true;
        true
    }

    fn select_preview_file(&mut self, path: &Path, steps: &[PreviewDirection]) -> bool {
        let Some(current) = self
            .view
            .iter()
            .position(|&index| self.entries[index].path == path)
        else {
            return false;
        };
        let Some(next) = preview_navigation::adjacent_file(current, self.view.len(), steps, |row| {
            !self.entries[self.view[row]].is_dir
        }) else {
            return false;
        };
        let path = self.entries[self.view[next]].path.clone();
        self.selection_mut().select_only(path);
        self.reveal_selection = true;
        true
    }

    fn start_address_edit(&mut self) {
        self.address_editing = true;
        self.address_focus = true;
        self.address_buffer = self
            .history
            .current()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
    }
}

impl Pane {
    fn move_tab(&mut self, id: u64, insert_at: usize) -> bool {
        let Some(from) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        let slot = insert_at.min(self.tabs.len());
        let to = slot - usize::from(slot > from);
        if from == to {
            return false;
        }

        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else {
            let remaining = self.active - usize::from(self.active > from);
            remaining + usize::from(remaining >= to)
        };
        true
    }

    fn active_tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }
}

impl WinFinderApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut session: winfinder_core::Session,
        ephemeral: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        session.normalize();
        apply_theme(&cc.egui_ctx, session.theme);
        let drop_layout = Arc::new(Mutex::new(DropLayout::default()));
        let (drop_tx, drop_rx) = channel();
        let shell_error = attach_shell(cc, Arc::clone(&drop_layout), drop_tx);
        winfinder_shell::center_on_primary_monitor();
        if session.window.maximized {
            cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        let (cloud_tx, cloud_rx) = cloud_status_worker(cc.egui_ctx.clone());
        let (load_tx, load_rx) = channel();
        let (op_tx, op_rx) = channel();
        let (preview_tx, requests) = channel::<(u64, PathBuf, PreviewFormat)>();
        let (preview_results, preview_rx) = channel();
        let preview_repaint = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            while let Ok(mut request) = requests.recv() {
                while let Ok(newer) = requests.try_recv() {
                    request = newer;
                }
                let (generation, path, format) = request;
                let preview = if preview_requires_download(&path) {
                    Preview::Error(PREVIEW_ONLINE_ONLY.to_string())
                } else {
                    match format {
                        PreviewFormat::Automatic => winfinder_preview::load(&path),
                        PreviewFormat::Text => winfinder_preview::load_as_text(&path),
                        PreviewFormat::Hex => winfinder_preview::load_as_hex(&path),
                    }
                };
                if preview_results.send((generation, path, preview)).is_err() {
                    break;
                }
                preview_repaint.request_repaint();
            }
        });
        let mut next_tab_id = 1;
        let mut panes = Vec::new();
        for pane_state in session.panes {
            let mut tabs: Vec<Tab> = pane_state
                .tabs
                .into_iter()
                .map(|state| {
                    let id = next_tab_id;
                    next_tab_id += 1;
                    Tab::from_state(state, id)
                })
                .collect();
            if tabs.is_empty() {
                tabs.push(Tab::from_state(TabState::default(), next_tab_id));
                next_tab_id += 1;
            }
            let active = pane_state.active_tab.min(tabs.len() - 1);
            panes.push(Pane {
                tabs,
                active,
                command: CommandInput::default(),
                tab_scroll: TabScroll::default(),
            });
        }

        let save_enabled = !ephemeral && std::env::var_os("WINFINDER_NO_SAVE").is_none();
        let mut app = Self {
            panes,
            preset: session.preset,
            split_x: session.split_x,
            split_y: session.split_y,
            active_pane: session.active_pane,
            preview: PreviewState::default(),
            pdf: PdfViewer::new(cc.egui_ctx.clone()),
            document_preview: DocumentPreviewWorker::new(cc.egui_ctx.clone()),
            favorites: session.favorites,
            search: SearchUi::new(&cc.egui_ctx, session.search_folders.clone(), save_enabled),
            search_folders: session.search_folders,
            sidebar_splits: session.sidebar_splits,
            search_tray: session.search_tray,
            #[cfg(windows)]
            tray: crate::search_tray::Tray::new(&cc.egui_ctx, session.search_tray && save_enabled),
            #[cfg(windows)]
            tray_exit: false,
            drive_tree: DriveTree::new(),
            cm_cache: egui_commonmark::CommonMarkCache::default(),
            status: shell_error.map(|error| (error, Instant::now())),
            #[cfg(windows)]
            audio_transfer: None,
            #[cfg(windows)]
            file_list_focused: true,
            dirty: false,
            last_save: Instant::now(),
            window_state: session.window,
            tab_scrollbar_window_rows: [0.0; 2],
            tab_scrollbar_resize: None,
            theme: session.theme,
            dialog: None,
            next_tab_id,
            load_tx,
            load_rx,
            cloud_tx,
            cloud_rx,
            op_tx,
            op_rx,
            archives: archive::Browser::default(),
            clipboard: None,
            clipboard_generation: 0,
            clipboard_sequence: 0,
            clipboard_system_owned: false,
            pending_select: None,
            operations: 0,
            launches: Vec::new(),
            last_auto_refresh: Instant::now(),
            drop_hover: None,
            drop_layout,
            drop_rx,
            pending_drag: None,
            save_enabled,
            thumbnails: ThumbnailStore::new(cc.egui_ctx.clone()),
            repaint_ctx: cc.egui_ctx.clone(),
            preview_tx,
            preview_rx,
        };
        for pane_index in 0..app.panes.len() {
            let Some(path) = app.panes[pane_index]
                .active_tab()
                .history
                .current()
                .cloned()
            else {
                continue;
            };
            app.request_load(pane_index, path, LoadKind::Startup);
        }
        app
    }

    fn tab_by_id_mut(&mut self, id: u64) -> Option<&mut Tab> {
        self.panes
            .iter_mut()
            .flat_map(|pane| pane.tabs.iter_mut())
            .find(|tab| tab.id == id)
    }

    fn request_load(&mut self, pane_idx: usize, path: PathBuf, kind: LoadKind) {
        let Some(pane) = self.panes.get_mut(pane_idx) else {
            return;
        };
        let tab = pane.active_tab_mut();
        if kind != LoadKind::Refresh {
            tab.cloud_generation.fetch_add(1, Ordering::AcqRel);
            tab.cloud_pending = false;
            tab.cloud_read_at = None;
            tab.type_query.clear();
            tab.type_query_at = None;
        }
        tab.generation = tab.generation.wrapping_add(1);
        tab.loading = true;
        tab.error = None;
        let generation = tab.generation;
        let tab_id = tab.id;
        let event_path = path.clone();
        let tx = self.load_tx.clone();
        let repaint = self.repaint_ctx.clone();
        std::thread::spawn(move || {
            let result = list_dir(&event_path);
            let _ = tx.send(LoadEvent {
                tab_id,
                generation,
                path: event_path,
                kind,
                result,
            });
            repaint.request_repaint();
        });
    }

    fn refresh_visible_panes(&mut self, ctx: &egui::Context) {
        let clicked_pane = ctx
            .input(|input| input.pointer.interact_pos().filter(|_| input.pointer.any_click()))
            .and_then(|pos| {
                self.panes.iter().take(self.preset.pane_count())
                    .position(|pane| pane.active_tab().content_rect.contains(pos))
            });
        let (focused, focus_gained) = ctx.input(|input| {
            (
                input.focused,
                input.events.iter().any(|event| {
                    matches!(event, egui::Event::WindowFocused(true))
                }),
            )
        });
        if !focused || self.dialog.is_some() || self.operations != 0 {
            return;
        }

        let visible = self.preset.pane_count();
        if clicked_pane.is_some() || focus_gained || self.last_auto_refresh.elapsed() >= AUTO_REFRESH {
            self.last_auto_refresh = Instant::now();
            for index in 0..visible {
                let tab = self.panes[index].active_tab();
                let refresh = clicked_pane == Some(index) || index == self.active_pane
                    || tab.one_drive_download_pending
                    || (focus_gained && tab.entries.iter().any(|entry| entry.one_drive.is_some()));
                if refresh
                    && !tab.address_editing
                    && !tab.loading
                    && let Some(path) = tab.history.current().cloned()
                {
                    self.request_load(index, path, LoadKind::Refresh);
                }
            }
        }
        ctx.request_repaint_after(AUTO_REFRESH.saturating_sub(self.last_auto_refresh.elapsed()));
    }

    fn apply_load_event(&mut self, event: LoadEvent, ctx: &egui::Context) {
        let pending = self.pending_select.take();
        let mut selected_pending = false;
        let mut success = false;
        let mut error_message = None;
        {
            let Some(tab) = self.tab_by_id_mut(event.tab_id) else {
                self.pending_select = pending;
                return;
            };
            if tab.generation != event.generation {
                self.pending_select = pending;
                return;
            }
            tab.loading = false;
            match event.result {
                Ok(mut entries) => {
                    success = true;
                    // Keep known icons during refresh while their replacements are queried.
                    let known: HashMap<_, _> = tab.entries.iter()
                        .filter(|entry| !entry.one_drive_icons.is_empty())
                        .map(|entry| (&entry.path, entry)).collect();
                    for entry in &mut entries {
                        if let Some(previous) = known.get(&entry.path)
                            && previous.attributes == entry.attributes && previous.modified == entry.modified
                        {
                            entry.one_drive_shared = previous.one_drive_shared;
                            entry.one_drive_icons.clone_from(&previous.one_drive_icons);
                        }
                    }
                    tab.apply_loaded_entries(event.path, event.kind, entries);
                    if event.kind != LoadKind::Refresh {
                        tab.address_editing = false;
                    }
                    if let Some(target) = pending.as_ref()
                        && target.parent() == tab.history.current().map(PathBuf::as_path)
                        && tab.entries.iter().any(|entry| &entry.path == target)
                    {
                        tab.selection_mut().select_only(target.clone());
                        selected_pending = true;
                    }
                }
                Err(err) => {
                    tab.error = Some(format!("{}: {err}", event.path.display()));
                    tab.loaded = true;
                    error_message = Some(format!("폴더를 열 수 없습니다: {err}"));
                }
            }
        }
        if !selected_pending {
            self.pending_select = pending;
        }
        if success {
            self.request_cloud_status(event.tab_id);
            self.dirty = true;
            if self.panes[self.active_pane].active_tab().id == event.tab_id
                && matches!(self.preview.origin, Some(PreviewOrigin::Pane(id)) if id == event.tab_id)
            {
                self.after_selection_changed(ctx);
            }
        }
        if let Some(message) = error_message {
            self.set_status(message);
        }
    }

    fn request_cloud_status(&mut self, tab_id: u64) {
        let Some(tab) = self.tab_by_id_mut(tab_id) else { return; };
        if tab.cloud_pending || tab.loading { return; }
        let due = tab.cloud_read_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(5));
        if !due && !tab.entries.iter().any(|entry| entry.one_drive.is_some() && entry.one_drive_icons.is_empty()) { return; }
        let entries: Vec<_> = tab.entries.iter().filter(|entry| entry.one_drive.is_some()).cloned().collect();
        if entries.is_empty() { return; }
        let job = CloudJob { tab_id, generation: tab.cloud_generation.load(Ordering::Acquire),
            current: Arc::downgrade(&tab.cloud_generation), entries };
        tab.cloud_pending = true;
        let _ = self.cloud_tx.send(job);
    }

    fn apply_cloud_event(&mut self, event: CloudEvent) {
        let Some(tab) = self.tab_by_id_mut(event.tab_id) else { return; };
        if tab.cloud_generation.load(Ordering::Acquire) != event.generation { return; }
        let updates: HashMap<_, _> = event.entries.into_iter().map(|entry| (entry.path.clone(), entry)).collect();
        for entry in &mut tab.entries {
            if let Some(update) = updates.get(&entry.path)
                && entry.attributes == update.attributes && entry.modified == update.modified
            {
                entry.one_drive_shared = update.one_drive_shared;
                entry.one_drive_icons.clone_from(&update.one_drive_icons);
            }
        }
        if event.complete {
            tab.cloud_pending = false;
            tab.cloud_read_at = Some(Instant::now());
        }
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        #[cfg(windows)]
        self.poll_audio_transfer();
        self.thumbnails.poll(ctx);
        self.pdf.poll(ctx);
        self.preview.wav.poll();
        if let Some(result) = self.document_preview.poll() {
            match result {
                Ok(()) => self.preview.shell_pending = false,
                Err(error) => self.shell_preview_failed(error),
            }
        }
        while let Ok((generation, path, preview)) = self.preview_rx.try_recv() {
            if self.preview.open
                && self.preview.generation == generation
                && self.preview.path.as_ref() == Some(&path)
            {
                self.apply_preview(ctx, path, preview);
            }
        }
        while let Ok(event) = self.load_rx.try_recv() {
            self.apply_load_event(event, ctx);
        }
        while let Ok(event) = self.cloud_rx.try_recv() {
            self.apply_cloud_event(event);
        }
        while let Some((pane, source, result)) = self.archives.poll() {
            match result {
                Ok(root) => {
                    if self.panes[pane].tabs.len() < winfinder_core::MAX_TABS_PER_PANE {
                        self.new_tab_at(pane, root);
                        self.close_preview();
                    } else {
                        self.navigate(ctx, pane, root);
                    }
                }
                Err(error) => {
                    self.set_status(format!("압축을 풀 수 없습니다: {} · {error}", source.display()));
                }
            }
        }
        while let Ok(result) = self.op_rx.try_recv() {
            self.operations = self.operations.saturating_sub(1);
            self.set_status(result.message);
            if result.success {
                if let Some((generation, sequence)) = result.clear_clipboard {
                    if Some(self.clipboard_generation) == generation {
                        self.clipboard = None;
                    }
                    let _ = winfinder_shell::clear_clipboard_if_unchanged(sequence);
                }
                if let Some(path) = result.select {
                    self.pending_select = Some(path);
                }
                for pane_index in 0..self.panes.len() {
                    if let Some(path) = self.panes[pane_index]
                        .active_tab()
                        .history
                        .current()
                        .cloned()
                    {
                        self.request_load(pane_index, path, LoadKind::Refresh);
                    }
                }
            }
        }
        while let Ok(event) = self.drop_rx.try_recv() {
            match event {
                DropEvent::Hover(site) => self.drop_hover = site,
                DropEvent::Transfer {
                    paths,
                    destination,
                    copy,
                } => {
                    let (operation, message) = if copy {
                        (
                            FileOperation::Copy {
                                items: paths,
                                destination,
                            },
                            "파일 또는 폴더를 복사했습니다",
                        )
                    } else {
                        (
                            FileOperation::Move {
                                items: paths,
                                destination,
                            },
                            "파일 또는 폴더를 이동했습니다",
                        )
                    };
                    self.start_file_operation(operation, message, None, None);
                }
                DropEvent::ShellCopy { destination, result } => match result {
                    Ok(()) => {
                        self.set_status("Windows에 파일 저장을 요청했습니다");
                        self.refresh_transfer_destination(&destination);
                    }
                    Err(error) => self.set_status(error),
                },
            }
        }
    }

    fn publish_drop_layout(&self, ctx: &egui::Context) {
        let mut layout = DropLayout {
            pixels_per_point: ctx.pixels_per_point(),
            panes: Vec::new(),
        };
        if self.dialog.is_none() {
            for (index, pane) in self.panes.iter().take(self.preset.pane_count()).enumerate() {
                let tab = pane.active_tab();
                if let Some(path) = tab.history.current()
                    && tab.content_rect.is_positive()
                    && tab.error.is_none()
                {
                    layout.panes.push(DropPane {
                        index,
                        bounds: tab.content_rect,
                        path: path.clone(),
                        folders: tab
                            .hit_rows
                            .iter()
                            .filter(|(_, _, is_dir)| *is_dir)
                            .map(|(rect, path, _)| (*rect, path.clone()))
                            .collect(),
                    });
                }
            }
        }
        if let Ok(mut current) = self.drop_layout.lock() {
            *current = layout;
        }
    }

    fn start_file_operation(
        &mut self,
        operation: FileOperation,
        message: &str,
        select: Option<PathBuf>,
        clear_clipboard: Option<(Option<u64>, u32)>,
    ) {
        self.operations += 1;
        self.set_status("파일 작업 중...");
        let tx = self.op_tx.clone();
        let success_message = message.to_string();
        let repaint = self.repaint_ctx.clone();
        std::thread::spawn(move || {
            let result = winfinder_shell::file_operation::perform(&operation);
            let (success, message) = match result {
                Ok(()) => (true, success_message),
                Err(err) => (false, format!("작업 실패: {err}")),
            };
            let _ = tx.send(OpResult {
                success,
                message,
                select,
                clear_clipboard,
            });
            repaint.request_repaint();
        });
    }

    fn set_status(&mut self, message: impl Into<String>) {
        self.status = Some((message.into(), Instant::now()));
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.panes
            .get(self.active_pane)?
            .active_tab()
            .selection
            .primary()
    }

    fn selected_paths(&self, pane_idx: usize) -> Vec<PathBuf> {
        self.panes
            .get(pane_idx)
            .map(|pane| pane.active_tab().selection.paths())
            .unwrap_or_default()
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.theme = match self.theme {
            Theme::Light => Theme::Dark,
            Theme::Dark => Theme::Light,
        };
        apply_theme(ctx, self.theme);
        self.dirty = true;
    }

    fn show_item_properties(&mut self, paths: &[PathBuf]) {
        if !paths.is_empty()
            && let Err(error) = winfinder_shell::show_properties(paths)
        {
            self.set_status(error);
        }
    }

    fn handle_space(
        &mut self,
        ctx: &egui::Context,
        show_properties: impl FnOnce(&mut Self, &[PathBuf]),
    ) {
        if let Some(folder) = self.selected_path().filter(|path| path.is_dir()) {
            show_properties(self, std::slice::from_ref(&folder));
        } else {
            self.toggle_preview(ctx);
        }
    }

    fn toggle_preview(&mut self, ctx: &egui::Context) {
        if self.preview.open {
            self.close_preview();
            return;
        }
        self.show_preview(ctx);
    }

    fn show_preview(&mut self, ctx: &egui::Context) {
        let Some(path) = self.selected_path() else {
            self.set_status("미리보기할 파일을 선택하세요");
            return;
        };
        if path.is_dir() {
            self.set_status("폴더는 미리보기를 지원하지 않습니다");
            return;
        }
        let tab = self.panes[self.active_pane].active_tab();
        self.preview.origin = Some(PreviewOrigin::Pane(tab.id));
        self.start_preview(ctx);
    }

    fn show_search_preview(
        &mut self,
        ctx: &egui::Context,
        target: search_ui::PreviewTarget,
        origin: Option<search_ui::SearchPreviewOrigin>,
        mail_reader: bool,
    ) {
        if !self.preview.open
            || self.preview.search_target.as_ref() != Some(&target)
            || self.preview.mail_reader != mail_reader
        {
            let reuse_reader = mail_reader && self.preview.mail_reader && self.preview.open;
            self.close_preview();
            self.preview.search_target = Some(target);
            self.preview.mail_reader = mail_reader;
            if reuse_reader {
                self.preview.open = true;
                self.refresh_preview(ctx);
            } else {
                self.start_preview(ctx);
            }
        }
        self.preview.origin = origin.map(PreviewOrigin::Search);
        self.preview.focus_requested = !mail_reader;
        #[cfg(windows)]
        if mail_reader {
            use windows::Win32::UI::WindowsAndMessaging::{
                FindWindowW, IsIconic, SW_SHOWNOACTIVATE, ShowWindow,
            };
            let title = windows::core::HSTRING::from(mail_reader_title());
            unsafe {
                if let Ok(window) = FindWindowW(windows::core::PCWSTR::null(), &title)
                    && IsIconic(window).as_bool()
                {
                    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                }
            }
        }
        ctx.request_repaint();
    }

    fn start_preview(&mut self, ctx: &egui::Context) {
        self.preview.format = PreviewFormat::Automatic;
        self.preview.zoom_steps = 0;
        self.preview.wav.reset_scale();
        let (size, position) = preview_initial_geometry(ctx);
        self.preview.initial_size = Some(size);
        self.preview.initial_position = position;
        self.preview.open = true;
        self.refresh_preview(ctx);
    }

    fn set_preview_format(&mut self, ctx: &egui::Context, format: PreviewFormat) {
        if self.preview.format != format {
            self.preview.format = format;
            self.preview.path = None;
            self.refresh_preview(ctx);
        }
    }

    fn close_preview(&mut self) {
        if let Some(search_ui::PreviewTarget::Pst { .. }) = self.preview.search_target.take() {
            self.search.close_pst_preview();
        }
        self.pdf.close();
        self.document_preview.close();
        self.preview.generation = self.preview.generation.wrapping_add(1);
        self.preview.open = false;
        self.preview.focus_requested = false;
        self.preview.origin = None;
        self.preview.shell_navigation = Arc::default();
        self.preview.mail_reader = false;
        self.preview.content = None;
        self.preview.large_text = None;
        self.preview.text_filter = PreviewFilter::default();
        self.preview.find_panel = TextPanel::default();
        self.preview.blf = None;
        self.preview.large_hex = None;
        self.preview.texture = None;
        self.preview.path = None;
        self.preview.audio = None;
        self.preview.wav.clear_file();
        self.preview.video = None;
        self.preview.video_error = None;
        self.preview.shell_pending = false;
        self.preview.shell_error = None;
    }

    fn refresh_preview(&mut self, ctx: &egui::Context) {
        let path = match &self.preview.search_target {
            Some(target) => Some(target.path().to_owned()),
            None => self.selected_path(),
        };
        let Some(path) = path else {
            self.close_preview();
            return;
        };
        if path.is_dir() {
            self.close_preview();
            return;
        }
        if self.preview.path.as_ref() == Some(&path) {
            return;
        }

        self.pdf.close();
        self.document_preview.close();
        self.preview.generation = self.preview.generation.wrapping_add(1);
        self.preview.shell_debounce = self.preview.path.is_some();
        self.preview.path = Some(path.clone());
        self.preview.content = None;
        self.preview.large_text = None;
        self.preview.text_filter = PreviewFilter::default();
        self.preview.find_panel = TextPanel::default();
        self.preview.blf = None;
        self.preview.large_hex = None;
        self.preview.texture = None;
        self.preview.audio = None;
        self.preview.wav.clear_file();
        self.preview.video = None;
        self.preview.video_error = None;
        self.preview.shell_error = None;
        self.preview.shell_close_requested = Arc::new(AtomicBool::new(false));
        self.preview.shell_find_requested = Arc::new(AtomicBool::new(false));
        self.preview.shell_navigation = Arc::default();
        if let Some(search_ui::PreviewTarget::Pst {
            location, query, ..
        }) = &self.preview.search_target
        {
            self.preview.shell_pending = false;
            self.search
                .request_pst_preview(location.clone(), query.clone());
            ctx.request_repaint();
            return;
        }
        if preview_requires_download(&path) {
            self.preview.shell_pending = false;
            self.preview.content = Some(Preview::Error(PREVIEW_ONLINE_ONLY.to_string()));
            ctx.request_repaint();
            return;
        }
        if self.preview.format == PreviewFormat::Automatic
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            self.preview.shell_pending = false;
            self.pdf.open(self.preview.generation, path);
            ctx.request_repaint();
            return;
        }
        if self.preview.format == PreviewFormat::Automatic && has_extension(&path, "wav") {
            self.preview.wav.open(path.clone(), ctx);
        }
        self.preview.shell_requested_at = Some(Instant::now());
        self.preview.shell_pending = self.preview.format == PreviewFormat::Automatic
            && !automatic_preview_uses_internal_reader(&path)
            && winfinder_shell::preview_handler_available(&path);
        if !self.preview.shell_pending {
            let _ = self
                .preview_tx
                .send((self.preview.generation, path, self.preview.format));
        }
        ctx.request_repaint();
    }

    fn apply_preview(&mut self, ctx: &egui::Context, path: PathBuf, preview: Preview) {
        if preview_requires_download(&path) {
            self.preview.content = Some(Preview::Error(PREVIEW_ONLINE_ONLY.to_string()));
            return;
        }
        let image = match &preview {
            Preview::Image {
                rgba,
                width,
                height,
            }
            | Preview::Pdf {
                rgba,
                width,
                height,
                ..
            } => Some((rgba, *width, *height)),
            _ => None,
        };
        let texture = image.map(|(rgba, width, height)| {
            let color =
                egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba);
            ctx.load_texture(
                format!("preview:{}", path.to_string_lossy()),
                color,
                TextureOptions::LINEAR,
            )
        });

        self.preview.audio = None;
        let audio = if matches!(preview, Preview::Audio { .. }) {
            match AudioPlayer::open(&path, has_extension(&path, "wav")) {
                Ok(player) => Some(player),
                Err(err) => {
                    self.set_status(err);
                    None
                }
            }
        } else {
            None
        };

        self.preview.video = None;
        self.preview.video_error = None;
        let video = if matches!(preview, Preview::Video { .. }) {
            match VideoPlayer::open(&path) {
                Ok(player) => Some(player),
                Err(error) => {
                    self.preview.video_error = Some(error);
                    None
                }
            }
        } else {
            None
        };

        self.preview.blf = match &preview {
            Preview::CanLog { size } => Some(BlfView::new(path.clone(), *size, ctx.clone())),
            _ => None,
        };
        self.preview.path = Some(path);
        self.preview.large_text = match &preview {
            Preview::LargeText { size } => Some(LargeTextView::new(
                self.preview.path.clone().unwrap(),
                *size,
                ctx.clone(),
            )),
            _ => None,
        };
        self.preview.large_hex = match &preview {
            Preview::Hex { size } => Some(LargeHexView::new(
                self.preview.path.clone().unwrap(),
                *size,
                ctx.clone(),
            )),
            _ => None,
        };
        self.preview.content = Some(preview);
        self.preview.texture = texture;
        self.preview.audio = audio;
        self.preview.video = video;
    }

    fn after_selection_changed(&mut self, ctx: &egui::Context) {
        if !self.preview.open || self.preview.search_target.is_some() {
            return;
        }
        match self.selected_path() {
            Some(path) if path.is_file() => {
                let tab = self.panes[self.active_pane].active_tab();
                self.preview.origin = Some(PreviewOrigin::Pane(tab.id));
                if self.preview.path.as_ref() != Some(&path) {
                    self.preview.format = PreviewFormat::Automatic;
                }
                self.refresh_preview(ctx)
            }
            _ => self.close_preview(),
        }
    }

    fn step_preview(&mut self, ctx: &egui::Context, steps: &[PreviewDirection]) -> bool {
        if steps.is_empty() || !self.preview.open || self.dialog.is_some() {
            return false;
        }
        match self.preview.origin.as_mut() {
            Some(PreviewOrigin::Pane(tab_id)) => {
                let Some(path) = self.preview.path.as_deref() else {
                    return false;
                };
                let Some(index) = self.panes[..self.preset.pane_count()]
                    .iter()
                    .position(|pane| pane.active_tab().id == *tab_id)
                else {
                    return false;
                };
                if !self.panes[index].active_tab_mut().select_preview_file(path, steps) {
                    return false;
                }
                self.active_pane = index;
                self.dirty = true;
            }
            Some(PreviewOrigin::Search(origin)) => {
                let Some(target) = self.search.step_preview(origin, steps) else {
                    return false;
                };
                if matches!(self.preview.search_target, Some(search_ui::PreviewTarget::Pst { .. }))
                    && !matches!(target, search_ui::PreviewTarget::Pst { .. })
                {
                    self.search.close_pst_preview();
                }
                if self.preview.path.as_deref() == Some(target.path()) {
                    // Different messages or attachments may refer to the same PST file.
                    self.preview.path = None;
                }
                self.preview.search_target = Some(target);
            }
            None => return false,
        }
        self.preview.format = PreviewFormat::Automatic;
        self.refresh_preview(ctx);
        true
    }

    fn navigate(&mut self, ctx: &egui::Context, pane_idx: usize, path: PathBuf) {
        if path.as_os_str().is_empty() {
            return;
        }
        let mut path = expand_home(path);
        if path.is_relative()
            && let Some(current) = self
                .panes
                .get(pane_idx)
                .and_then(|pane| pane.active_tab().history.current().cloned())
        {
            path = current.join(path);
        }
        self.request_load(pane_idx, path, LoadKind::Navigate);
        self.close_preview();
        self.dirty = true;
        ctx.request_repaint();
    }

    fn go_back(&mut self, ctx: &egui::Context, pane_idx: usize) {
        let target = self
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.active_tab().history.back_target());
        if let Some(path) = target {
            self.request_load(pane_idx, path, LoadKind::Back);
            self.close_preview();
            self.dirty = true;
            ctx.request_repaint();
        }
    }

    fn go_forward(&mut self, ctx: &egui::Context, pane_idx: usize) {
        let target = self
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.active_tab().history.forward_target());
        if let Some(path) = target {
            self.request_load(pane_idx, path, LoadKind::Forward);
            self.close_preview();
            self.dirty = true;
            ctx.request_repaint();
        }
    }

    fn go_up(&mut self, ctx: &egui::Context, pane_idx: usize) {
        let current = self
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.active_tab().history.current());
        if let Some(path) = current
            .and_then(|path| parent_folder(path, self.archives.containing_folder(path)))
            .map(Path::to_path_buf)
        {
            self.navigate(ctx, pane_idx, path);
        }
    }

    fn open_path(&mut self, ctx: &egui::Context, pane_idx: usize, path: PathBuf) {
        if path.is_dir() {
            self.navigate(ctx, pane_idx, path);
        } else if let Some(format) = archive::Format::from_path(&path) {
            self.archives.start(ctx, pane_idx, path, format);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        } else {
            self.launch_file(path);
        }
    }

    fn launch_file(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        self.launches.push((Instant::now(), rx));
        let ctx = self.repaint_ctx.clone();
        std::thread::spawn(move || {
            // Let the first busy-cursor frame reach the window before launching.
            std::thread::sleep(Duration::from_millis(60));
            let _ = tx.send(winfinder_shell::launch_file(&path));
            ctx.request_repaint();
        });
        self.repaint_ctx.request_repaint();
    }

    fn update_launch_cursor(&mut self, ctx: &egui::Context) {
        let mut errors = Vec::new();
        self.launches.retain(|(started, rx)| match rx.try_recv() {
            Ok(result) => {
                if let Err(error) = result { errors.push(error); return false; }
                started.elapsed() < Duration::from_millis(700)
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => started.elapsed() < Duration::from_millis(700),
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
        });
        for error in errors { self.set_status(format!("열기 실패: {error}")); }
        if !self.launches.is_empty() || self.archives.is_extracting()
            || (self.preview.open && (self.preview.content.is_none() || self.preview.shell_pending))
        {
            ctx.set_cursor_icon(egui::CursorIcon::Progress);
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn new_tab(&mut self, pane_idx: usize) {
        let current = self
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.active_tab().history.current().cloned())
            .unwrap_or_else(winfinder_core::state::default_dir);
        self.new_tab_at(pane_idx, current);
    }

    fn new_tab_at(&mut self, pane_idx: usize, path: PathBuf) {
        let Some(pane) = self.panes.get_mut(pane_idx) else {
            return;
        };
        if pane.tabs.len() >= winfinder_core::MAX_TABS_PER_PANE {
            self.set_status(format!(
                "탭은 최대 {}개입니다",
                winfinder_core::MAX_TABS_PER_PANE
            ));
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let state = TabState {
            history: History::new(path.clone()),
            ..TabState::default()
        };
        pane.tabs.push(Tab::from_state(state, id));
        pane.active = pane.tabs.len() - 1;
        self.request_load(pane_idx, path, LoadKind::Startup);
        self.dirty = true;
    }

    fn close_tab(&mut self, pane_idx: usize, index: usize) {
        let Some(pane) = self.panes.get_mut(pane_idx) else {
            return;
        };
        if pane.tabs.len() <= 1 {
            self.set_status("마지막 탭은 닫을 수 없습니다");
            return;
        }
        if index >= pane.tabs.len() {
            return;
        }
        pane.tabs.remove(index);
        if pane.active >= pane.tabs.len() {
            pane.active = pane.tabs.len() - 1;
        } else if index < pane.active {
            pane.active -= 1;
        }
        if let Some(path) = pane.active_tab().history.current().cloned() {
            self.request_load(pane_idx, path, LoadKind::Refresh);
        }
        self.dirty = true;
        self.close_preview();
    }

    fn switch_tab(&mut self, pane_idx: usize, index: usize) {
        let target = {
            let Some(pane) = self.panes.get_mut(pane_idx) else {
                return;
            };
            if index >= pane.tabs.len() {
                return;
            }
            pane.active = index;
            pane.active_tab().history.current().cloned()
        };
        if let Some(path) = target {
            self.request_load(pane_idx, path, LoadKind::Refresh);
        }
        self.dirty = true;
        self.close_preview();
    }

    fn reload_pane(&mut self, pane_idx: usize) {
        if let Some(path) = self
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.active_tab().history.current().cloned())
        {
            self.request_load(pane_idx, path, LoadKind::Refresh);
        }
        self.dirty = true;
    }

    fn reload_active(&mut self) {
        self.reload_pane(self.active_pane);
    }

    fn new_window(&mut self, path: PathBuf) {
        let Ok(exe) = std::env::current_exe() else {
            self.set_status("실행 파일 경로를 찾을 수 없습니다");
            return;
        };
        match std::process::Command::new(exe)
            .arg("--path")
            .arg(path)
            .env("WINFINDER_NO_SAVE", "1")
            .spawn()
        {
            Ok(_) => self.set_status("새 창을 열었습니다"),
            Err(err) => self.set_status(format!("새 창 열기 실패: {err}")),
        }
    }

    fn move_selection(&mut self, ctx: &egui::Context, delta: isize, extend: bool) {
        if !extend
            && self.preview.open
            && matches!(self.preview.origin, Some(PreviewOrigin::Pane(id))
                if id == self.panes[self.active_pane].active_tab().id)
        {
            let step = if delta < 0 {
                PreviewDirection::Previous
            } else {
                PreviewDirection::Next
            };
            self.step_preview(ctx, &[step]);
            return;
        }
        let Some(pane) = self.panes.get_mut(self.active_pane) else {
            return;
        };
        let tab = pane.active_tab_mut();
        let has_parent = tab.history.current().is_some_and(|path| {
            parent_folder(path, self.archives.containing_folder(path)).is_some()
        });
        if tab.move_selection(delta, extend, has_parent) {
            self.dirty = true;
            self.after_selection_changed(ctx);
        }
    }

    fn find_typed_name(&mut self, ctx: &egui::Context, text: &str) {
        let Some(pane) = self.panes.get_mut(self.active_pane) else {
            return;
        };
        let tab = pane.active_tab_mut();
        let now = Instant::now();
        if tab
            .type_query_at
            .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(3))
        {
            tab.type_query.clear();
        }
        tab.type_query.push_str(text);
        tab.type_query_at = Some(now);
        let needle = tab.type_query.to_lowercase();
        let find = |query: &str| {
            tab.view
                .iter()
                .position(|&index| tab.entries[index].name.to_lowercase().starts_with(query))
        };
        let target = find(&needle).or_else(|| {
            tab.type_query = text.to_string();
            find(&text.to_lowercase())
        });
        if let Some(row) = target {
            let path = tab.entries[tab.view[row]].path.clone();
            tab.selection_mut().select_only(path);
            tab.scroll = (row as f32 * tab.row_pitch).max(0.0);
            self.dirty = true;
            self.after_selection_changed(ctx);
        }
    }

    fn open_selected(&mut self, ctx: &egui::Context) {
        if self.panes[self.active_pane].active_tab().parent_selected {
            self.go_up(ctx, self.active_pane);
        } else if let Some(path) = self.selected_path() {
            self.open_path(ctx, self.active_pane, path);
        }
    }

    fn copy_selection(&mut self, cut: bool) {
        let paths = self.selected_paths(self.active_pane);
        if paths.is_empty() {
            self.set_status("복사할 항목을 선택하세요");
            return;
        }
        let result = winfinder_shell::set_clipboard_files(&paths, cut);
        self.clipboard_system_owned = result.is_ok();
        match result {
            Ok(()) => self.set_status(if cut {
                "잘라내기 했습니다"
            } else {
                "복사했습니다"
            }),
            Err(_) => self.set_status(if cut {
                "내부 클립보드에 잘라내기 했습니다"
            } else {
                "내부 클립보드에 복사했습니다"
            }),
        }
        self.clipboard = Some(ClipboardFiles { paths, cut });
        self.clipboard_generation = self.clipboard_generation.wrapping_add(1);
        self.clipboard_sequence = winfinder_shell::clipboard_sequence();
        self.dirty = true;
    }

    fn update_clipboard(&mut self) {
        if self.clipboard.is_some()
            && winfinder_shell::clipboard_sequence() != self.clipboard_sequence
        {
            self.clipboard = None;
        }
    }

    fn cancel_cut(&mut self) -> bool {
        if !self
            .clipboard
            .as_ref()
            .is_some_and(|clipboard| clipboard.cut)
        {
            return false;
        }
        if self.clipboard_system_owned
            && let Err(error) =
                winfinder_shell::clear_clipboard_if_unchanged(self.clipboard_sequence)
        {
            self.set_status(error);
            return true;
        }
        self.clipboard = None;
        self.set_status("잘라내기를 취소했습니다");
        self.repaint_ctx.request_repaint_of(egui::ViewportId::ROOT);
        true
    }

    fn paste_into(&mut self, destination: PathBuf) {
        let fallback = !self.clipboard_system_owned
            && winfinder_shell::clipboard_sequence() == self.clipboard_sequence;
        let clipboard = match self.clipboard.clone().filter(|_| fallback) {
            Some(clipboard) => clipboard,
            None => {
                match winfinder_shell::paste_clipboard_files(&destination) {
                    Ok(true) => {
                        self.set_status("Windows에 파일 붙여넣기를 요청했습니다");
                        self.refresh_transfer_destination(&destination);
                    }
                    Ok(false) => self.set_status("붙여넣을 파일이 없습니다"),
                    Err(error) => self.set_status(error),
                }
                return;
            }
        };
        let (operation, message) = if clipboard.cut {
            (
                FileOperation::Move {
                    items: clipboard.paths.clone(),
                    destination,
                },
                "이동했습니다",
            )
        } else {
            (
                FileOperation::Copy {
                    items: clipboard.paths.clone(),
                    destination,
                },
                "복사했습니다",
            )
        };
        let clear_clipboard = clipboard.cut.then_some((Some(self.clipboard_generation), 0));
        self.start_file_operation(operation, message, None, clear_clipboard);
    }

    fn refresh_transfer_destination(&mut self, destination: &Path) {
        for index in 0..self.preset.pane_count() {
            let current = self.panes[index].active_tab().history.current();
            if current.map(PathBuf::as_path) == Some(destination) {
                self.request_load(index, destination.to_path_buf(), LoadKind::Refresh);
            }
        }
    }

    fn start_rename(&mut self) {
        let Some(path) = self.selected_path() else {
            self.set_status("이름을 변경할 항목을 선택하세요");
            return;
        };
        self.start_rename_path(path);
    }

    fn start_rename_path(&mut self, path: PathBuf) {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.dialog = Some(Dialog::Rename { path, name, focus_end: true });
    }

    fn start_new_folder(&mut self) {
        let Some(parent) = self
            .panes
            .get(self.active_pane)
            .and_then(|pane| pane.active_tab().history.current().cloned())
        else {
            return;
        };
        self.start_new_folder_at(parent);
    }

    fn start_new_folder_at(&mut self, parent: PathBuf) {
        let name = unique_name(&parent, "새 폴더");
        self.dialog = Some(Dialog::NewFolder {
            parent,
            name,
            focus: true,
        });
    }

    fn start_delete(&mut self) {
        self.start_delete_items(self.selected_paths(self.active_pane), false);
    }

    fn start_delete_items(&mut self, items: Vec<PathBuf>, permanent: bool) {
        if items.is_empty() {
            self.set_status("삭제할 항목을 선택하세요");
            return;
        }
        self.dialog = Some(Dialog::Delete { items, permanent });
    }

    #[cfg(windows)]
    fn start_audio_shortcut(&mut self, shortcut: AudioShortcut) {
        if self.audio_transfer.is_some() {
            self.set_status("암호화 또는 복원 작업이 진행 중입니다.");
            return;
        }
        let paths = self.selected_paths(self.active_pane);
        let [source] = paths.as_slice() else {
            self.set_status("파일 한 개를 선택하세요.");
            return;
        };
        if !source.is_file() {
            self.set_status("일반 파일 한 개를 선택하세요.");
            return;
        }
        match shortcut {
            AudioShortcut::Encrypt => match audio_transfer::estimate(source) {
                Ok(estimate) => {
                    self.dialog = Some(Dialog::EncryptAudio {
                        source: source.clone(),
                        estimate,
                    });
                }
                Err(error) => self.set_status(error),
            },
            AudioShortcut::Decrypt => {
                if !has_extension(source, "wav") {
                    self.set_status("복원할 녹음 WAV 파일을 선택하세요.");
                    return;
                }
                let parent = source.parent().unwrap_or_else(|| Path::new("."));
                let Some(key) = rfd::FileDialog::new()
                    .set_title("복원 키 파일 선택")
                    .set_directory(parent)
                    .add_filter("winFinder 키", &["txt", "wfkey"])
                    .pick_file()
                else {
                    return;
                };
                let Some(destination) = rfd::FileDialog::new()
                    .set_title("복원한 파일을 저장할 폴더 선택")
                    .set_directory(parent)
                    .pick_folder()
                else {
                    return;
                };
                let source = source.clone();
                self.run_audio_transfer(AudioProgress::FindingStart, move |update| {
                    audio_transfer::decrypt(&source, &key, &destination, update)
                });
            }
        }
    }

    #[cfg(windows)]
    fn run_audio_transfer(
        &mut self,
        initial: AudioProgress,
        task: impl FnOnce(&mut dyn FnMut(AudioProgress)) -> Result<PathBuf, String> + Send + 'static,
    ) {
        let (sender, updates) = channel();
        let repaint = self.repaint_ctx.clone();
        let worker = std::thread::Builder::new().name("audio-transfer".to_owned()).spawn(move || {
            let mut previous = initial;
            let result = task(&mut |progress| {
                if progress != previous {
                    previous = progress;
                    let _ = sender.send(AudioTransferEvent::Progress(progress));
                    repaint.request_repaint();
                }
            });
            let _ = sender.send(AudioTransferEvent::Done(result));
            repaint.request_repaint();
        });
        match worker {
            Ok(_) => self.audio_transfer = Some(AudioTransferJob { updates, progress: initial }),
            Err(error) => self.set_status(format!("오디오 작업을 시작할 수 없습니다. {error}")),
        }
    }

    #[cfg(windows)]
    fn poll_audio_transfer(&mut self) {
        let Some(job) = &mut self.audio_transfer else {
            return;
        };
        let result = loop {
            match job.updates.try_recv() {
                Ok(AudioTransferEvent::Progress(progress)) => job.progress = progress,
                Ok(AudioTransferEvent::Done(result)) => break result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    break Err("오디오 작업이 중단되었습니다.".to_owned());
                }
            }
        };
        let encrypting = matches!(job.progress, AudioProgress::Encrypting(_));
        self.audio_transfer = None;
        match result {
            Ok(path) => {
                let action = if encrypting { "WAV 저장 완료" } else { "파일 복원 완료" };
                self.set_status(format!("{action} · {}", path.display()));
                self.pending_select = Some(path);
                for index in 0..self.panes.len() {
                    self.reload_pane(index);
                }
            }
            Err(error) => self.set_status(error),
        }
    }

    fn apply_dialog(&mut self, dialog: Dialog) {
        match dialog {
            #[cfg(windows)]
            Dialog::EncryptAudio { source, .. } => {
                let parent = source.parent().unwrap_or_else(|| Path::new("."));
                let default_name = source.file_name().unwrap_or_default().to_string_lossy();
                let Some(mut key) = rfd::FileDialog::new()
                    .set_title("암호화 키 파일 저장")
                    .set_directory(parent)
                    .set_file_name(format!("{default_name}.wfkey.txt"))
                    .add_filter("텍스트 키", &["txt"])
                    .save_file()
                else {
                    return;
                };
                if !has_extension(&key, "txt") {
                    let mut name = key.into_os_string();
                    name.push(".txt");
                    key = PathBuf::from(name);
                }
                self.run_audio_transfer(AudioProgress::Encrypting(0), move |update| {
                    audio_transfer::encrypt(&source, &key, update)
                });
            }
            Dialog::Rename { path, name, .. } => {
                let name = name.trim();
                if !is_valid_name(name) {
                    self.set_status("사용할 수 없는 이름입니다");
                    return;
                }
                let Some(parent) = path.parent() else {
                    self.set_status("이름을 변경할 수 없는 경로입니다");
                    return;
                };
                let target = parent.join(name);
                if target == path {
                    return;
                }
                if target.exists() {
                    self.set_status(format!("이미 존재합니다: {}", target.display()));
                    return;
                }
                self.start_file_operation(
                    FileOperation::Rename {
                        path,
                        new_name: name.to_string(),
                    },
                    "이름을 변경했습니다",
                    Some(target),
                    None,
                );
            }
            Dialog::NewFolder { parent, name, .. } => {
                let name = name.trim();
                if !is_valid_name(name) {
                    self.set_status("사용할 수 없는 폴더 이름입니다");
                    return;
                }
                let target = parent.join(name);
                if target.exists() {
                    self.set_status(format!("이미 존재합니다: {}", target.display()));
                    return;
                }
                self.start_file_operation(
                    FileOperation::CreateFolder {
                        parent,
                        name: name.to_string(),
                    },
                    "새 폴더를 만들었습니다",
                    Some(target),
                    None,
                );
            }
            Dialog::Delete { items, permanent } => {
                self.close_preview();
                self.start_file_operation(
                    FileOperation::Delete { items, permanent },
                    if permanent {
                        "영구 삭제했습니다"
                    } else {
                        "휴지통으로 이동했습니다"
                    },
                    None,
                    None,
                );
            }
        }
    }

    fn dialog_window(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut cancel = false;
        let mut confirm = false;
        let title = match &dialog {
            Dialog::Rename { .. } => "이름 변경",
            Dialog::NewFolder { .. } => "새 폴더",
            Dialog::Delete { .. } => "삭제 확인",
            #[cfg(windows)]
            Dialog::EncryptAudio { .. } => "암호화 WAV 만들기",
        };

        let mut open = true;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(320.0);
                if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                    cancel = true;
                }
                match &mut dialog {
                    #[cfg(windows)]
                    Dialog::EncryptAudio { source, estimate } => {
                        ui.label(source.file_name().unwrap_or_default().to_string_lossy());
                        ui.label(format!(
                            "예상 재생 시간 {}분 {:02}초 · WAV {}",
                            estimate.seconds / 60,
                            estimate.seconds % 60,
                            format_size(estimate.wav_bytes),
                        ));
                        ui.label("복원에 필요한 키 파일을 별도로 저장합니다.");
                        if ui.input(|input| input.key_pressed(Key::Enter)) {
                            confirm = true;
                        }
                    }
                    Dialog::Rename { path, name, focus_end } => {
                        ui.label(format!("{}", path.display()));
                        let mut output = egui::TextEdit::singleline(name).desired_width(280.0).show(ui);
                        if *focus_end {
                            output.response.request_focus();
                            output.state.cursor.set_char_range(Some(egui::text::CCursorRange::one(
                                egui::text::CCursor::new(name.chars().count()),
                            )));
                            output.state.store(ui.ctx(), output.response.id);
                            *focus_end = false;
                        }
                        if ui.input(|input| input.key_pressed(Key::Enter)) {
                            confirm = true;
                        }
                    }
                    Dialog::NewFolder { parent, name, focus } => {
                        ui.label(format!("{}", parent.display()));
                        let response =
                            ui.add(egui::TextEdit::singleline(name).desired_width(280.0));
                        // Repeated focus requests interrupt the active IME composition.
                        if *focus {
                            response.request_focus();
                            *focus = false;
                        }
                        if ui.input(|input| input.key_pressed(Key::Enter)) {
                            confirm = true;
                        }
                    }
                    Dialog::Delete { items, permanent } => {
                        if ui.input(|input| input.key_pressed(Key::Enter)) {
                            confirm = true;
                        }
                        let action = if *permanent {
                            "영구 삭제"
                        } else {
                            "휴지통으로 이동"
                        };
                        let mut preview = String::new();
                        for item in items.iter().take(8) {
                            preview.push_str(&format!("\n{}", item.display()));
                        }
                        if items.len() > 8 {
                            preview.push_str(&format!("\n... 외 {}개", items.len() - 8));
                        }
                        ui.label(format!(
                            "다음 {}개 항목을 {action}할까요?{preview}",
                            items.len()
                        ));
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("취소").clicked() {
                        cancel = true;
                    }
                    let confirm_button = match &dialog {
                        Dialog::Delete { .. } => egui::Button::selectable(true, "확인"),
                        #[cfg(windows)]
                        Dialog::EncryptAudio { .. } => egui::Button::new("키 파일 선택 및 암호화"),
                        _ => egui::Button::new("확인"),
                    };
                    if ui.add(confirm_button).clicked() {
                        confirm = true;
                    }
                });
            });

        if !open {
            cancel = true;
        }
        if cancel {
            self.dialog = None;
        } else if confirm {
            self.apply_dialog(dialog);
            self.dialog = None;
        } else {
            self.dialog = Some(dialog);
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let preview_open = self.preview.open;
        #[cfg(windows)]
        if let Some(pointer) = ctx.input(|input| {
            input.pointer.any_pressed().then(|| input.pointer.interact_pos()).flatten()
        }) {
            self.file_list_focused = self.panes.iter().take(self.preset.pane_count())
                .any(|pane| pane.active_tab().content_rect.contains(pointer));
        }
        if self.dialog.is_some() {
            return;
        }
        if self
            .preview
            .shell_close_requested
            .swap(false, Ordering::AcqRel)
        {
            self.close_preview();
            return;
        }
        if let Some(index) =
            ctx.input_mut(|input| consume_pane_shortcut(input, self.preset.pane_count()))
        {
            if self.active_pane != index {
                self.active_pane = index;
                self.dirty = true;
            }
            #[cfg(windows)]
            {
                self.file_list_focused = true;
            }
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
            return;
        }
        if ctx.egui_wants_keyboard_input() {
            if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
                && !self.cancel_cut()
            {
                self.close_preview();
            }
            return;
        }

        #[cfg(windows)]
        if self.file_list_focused
            && let Some(shortcut) = ctx.input_mut(consume_audio_shortcut)
        {
            self.start_audio_shortcut(shortcut);
            return;
        }

        let mut space = false;
        let mut up = false;
        let mut down = false;
        let mut enter_folder = false;
        let mut shift_up = false;
        let mut shift_down = false;
        let mut rename_f2 = false;
        let mut open = false;
        let mut enter = false;
        let mut escape = false;
        let mut parent = false;
        let mut back = false;
        let mut forward = false;
        let mut new_tab = false;
        let mut close_tab = false;
        let mut next_tab = false;
        let mut prev_tab = false;
        let mut delete = false;
        let mut permanent_delete = false;
        let mut new_folder = false;
        let mut refresh = false;
        let mut select_all = false;
        let mut copy = false;
        let mut cut = false;
        let mut paste = false;
        let mut properties = false;
        let mut address = false;
        let typed = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| {
                    if input.modifiers.command || input.modifiers.alt {
                        return None;
                    }
                    match event {
                        egui::Event::Text(text)
                            if !text.is_empty() && !text.chars().any(char::is_control) =>
                        {
                            Some(text.clone())
                        }
                        _ => None,
                    }
                })
                .collect::<String>()
        });

        ctx.input_mut(|input| {
            space = input.consume_key(Modifiers::NONE, Key::Space);
            rename_f2 = input.consume_key(Modifiers::NONE, Key::F2);
            open = input.consume_key(Modifiers::COMMAND, Key::O);
            escape = input.consume_key(Modifiers::NONE, Key::Escape);
            back = input.consume_key(Modifiers::ALT, Key::ArrowLeft);
            forward = input.consume_key(Modifiers::ALT, Key::ArrowRight);
            parent = input.consume_key(Modifiers::ALT, Key::ArrowUp)
                || input.consume_key(Modifiers::NONE, Key::Backspace);
            shift_up = input.consume_key(Modifiers::SHIFT, Key::ArrowUp);
            (enter_folder, shift_down, down) = consume_down_shortcuts(input);
            up = input.consume_key(Modifiers::NONE, Key::ArrowUp);
            permanent_delete = input.consume_key(Modifiers::SHIFT, Key::Delete);
            delete = input.consume_key(Modifiers::NONE, Key::Delete);
            properties = input.consume_key(Modifiers::ALT, Key::Enter);
            enter = input.consume_key(Modifiers::NONE, Key::Enter);
            new_folder = input.consume_key(Modifiers::COMMAND, Key::N);
            new_tab = input.consume_key(Modifiers::COMMAND, Key::T);
            close_tab = input.consume_key(Modifiers::COMMAND, Key::W);
            (prev_tab, next_tab) = consume_tab_shortcuts(input);
            refresh = input.consume_key(Modifiers::NONE, Key::F5);
            select_all = input.consume_key(Modifiers::COMMAND, Key::A);
            copy = !preview_open
                && (input.consume_key(Modifiers::COMMAND, Key::C)
                    || input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Copy)));
            cut = input.consume_key(Modifiers::COMMAND, Key::X)
                || input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Cut));
            paste = input.consume_key(Modifiers::COMMAND, Key::V)
                || input
                    .events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Paste(_)));
            address = input.consume_key(Modifiers::COMMAND, Key::L)
                || input.consume_key(Modifiers::ALT, Key::D);
        });

        if space {
            self.handle_space(ctx, Self::show_item_properties);
        }
        if escape && !self.cancel_cut() {
            self.close_preview();
        }
        #[cfg(windows)]
        if up || down || shift_up || shift_down || select_all {
            self.file_list_focused = true;
        }
        if up {
            self.move_selection(ctx, -1, false);
        }
        if down {
            self.move_selection(ctx, 1, false);
        }
        if enter_folder
            && (self.panes[self.active_pane].active_tab().parent_selected
                || self.selected_path().is_some_and(|path| path.is_dir()))
        {
            self.open_selected(ctx);
        }
        if shift_up {
            self.move_selection(ctx, -1, true);
        }
        if shift_down {
            self.move_selection(ctx, 1, true);
        }
        if enter || open {
            self.open_selected(ctx);
        }
        if rename_f2 {
            self.start_rename();
        }
        if parent {
            self.go_up(ctx, self.active_pane);
        }
        if back {
            self.go_back(ctx, self.active_pane);
        }
        if forward {
            self.go_forward(ctx, self.active_pane);
        }
        if new_tab {
            self.new_tab(self.active_pane);
        }
        if new_folder {
            self.start_new_folder();
        }
        if delete {
            self.start_delete_items(self.selected_paths(self.active_pane), false);
        }
        if permanent_delete {
            self.start_delete_items(self.selected_paths(self.active_pane), true);
        }
        if refresh {
            self.reload_active();
        }
        if select_all {
            if let Some(pane) = self.panes.get_mut(self.active_pane) {
                let tab = pane.active_tab_mut();
                let ordered = tab.ordered_paths();
                tab.selection_mut().select_all(&ordered);
            }
            self.dirty = true;
            self.after_selection_changed(ctx);
        }
        if copy {
            self.copy_selection(false);
        }
        if cut {
            self.copy_selection(true);
        }
        if paste
            && let Some(path) = self
                .panes
                .get(self.active_pane)
                .and_then(|pane| pane.active_tab().history.current().cloned())
        {
            self.paste_into(path);
        }
        if properties {
            let paths = self.selected_paths(self.active_pane);
            self.show_item_properties(&paths);
        }
        if address && let Some(pane) = self.panes.get_mut(self.active_pane) {
            pane.active_tab_mut().start_address_edit();
        }
        if close_tab {
            let index = self.panes[self.active_pane].active;
            self.close_tab(self.active_pane, index);
        }
        let pane = &self.panes[self.active_pane];
        if (next_tab || prev_tab) && pane.tabs.len() > 1 {
            let count = pane.tabs.len();
            let index = if next_tab {
                (pane.active + 1) % count
            } else {
                (pane.active + count - 1) % count
            };
            self.switch_tab(self.active_pane, index);
        }
        if !typed.is_empty() {
            self.find_typed_name(ctx, &typed);
        }
    }

    fn apply_action(&mut self, ctx: &egui::Context, pane_idx: usize, action: Action) {
        match action {
            Action::Select(path) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().selection_mut().select_only(path);
                }
                self.dirty = true;
                self.after_selection_changed(ctx);
            }
            Action::ToggleSelect(path) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().selection_mut().toggle(path);
                }
                self.dirty = true;
                self.after_selection_changed(ctx);
            }
            Action::SelectRange(path, additive) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    let tab = pane.active_tab_mut();
                    let ordered = tab.ordered_paths();
                    if let Some(index) = ordered.iter().position(|item| item == &path) {
                        tab.selection_mut().select_range(&ordered, index, additive);
                    }
                }
                self.dirty = true;
                self.after_selection_changed(ctx);
            }
            Action::Open(path) => self.open_path(ctx, pane_idx, path),
            Action::OpenInNewTab(path) => self.new_tab_at(pane_idx, path),
            Action::OpenInOtherPane(path) => {
                let count = self.preset.pane_count();
                if count < 2 {
                    self.set_status("다른 패널이 없습니다");
                } else {
                    let other = (pane_idx + 1) % count;
                    self.navigate(ctx, other, path);
                }
            }
            Action::OpenInNewWindow(path) => self.new_window(path),
            Action::NewTab => self.new_tab(pane_idx),
            Action::CloseTab(index) => self.close_tab(pane_idx, index),
            Action::SwitchTab(index) => self.switch_tab(pane_idx, index),
            Action::MoveTab { id, insert_at } => {
                if self.panes[pane_idx].move_tab(id, insert_at) {
                    self.dirty = true;
                    ctx.request_repaint_after(SAVE_DEBOUNCE);
                }
            }
            Action::Navigate(path) => self.navigate(ctx, pane_idx, path),
            Action::RunCommand(path, command) => match run_terminal_command(&path, &command) {
                Ok(_) => {
                    if let Some(pane) = self.panes.get_mut(pane_idx)
                        && pane.command.text == command
                    {
                        pane.command = CommandInput::default();
                    }
                }
                Err(err) => self.set_status(err),
            },
            Action::StartAddressEdit => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().start_address_edit();
                }
            }
            Action::SetView(mode) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().view_mode = mode;
                }
                self.dirty = true;
            }
            Action::SetHidden(show) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    let tab = pane.active_tab_mut();
                    tab.show_hidden = show;
                    tab.rebuild_view();
                }
                self.dirty = true;
            }
            Action::SetShowExtensions(show) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().show_extensions = show;
                }
                self.dirty = true;
            }
            Action::ColumnsChanged => {
                self.dirty = true;
            }
            Action::SetSort(key) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    let tab = pane.active_tab_mut();
                    if tab.sort == key {
                        tab.sort_desc = !tab.sort_desc;
                    } else {
                        tab.sort = key;
                        tab.sort_desc = false;
                    }
                    tab.apply_sort();
                }
                self.dirty = true;
            }
            Action::SetSortDesc(desc) => {
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    let tab = pane.active_tab_mut();
                    tab.sort_desc = desc;
                    tab.apply_sort();
                }
                self.dirty = true;
            }
            Action::Refresh => {
                self.reload_pane(pane_idx);
                self.set_status("새로 고침했습니다");
            }
            Action::NewFolder(parent) => {
                self.active_pane = pane_idx;
                self.start_new_folder_at(parent);
            }
            Action::Rename(path) => {
                self.active_pane = pane_idx;
                self.start_rename_path(path);
            }
            Action::Delete(items, permanent) => {
                self.active_pane = pane_idx;
                self.start_delete_items(items, permanent);
            }
            Action::Preview(path) => {
                self.active_pane = pane_idx;
                if let Some(pane) = self.panes.get_mut(pane_idx) {
                    pane.active_tab_mut().selection_mut().select_only(path);
                }
                self.dirty = true;
                self.show_preview(ctx);
            }
            Action::CopyPath(paths) => {
                if !paths.is_empty() {
                    let text = paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n");
                    ctx.copy_text(text);
                    self.set_status("경로를 복사했습니다");
                }
            }
            Action::Copy => {
                self.active_pane = pane_idx;
                self.copy_selection(false);
            }
            Action::Cut => {
                self.active_pane = pane_idx;
                self.copy_selection(true);
            }
            Action::Paste(destination) => {
                self.active_pane = pane_idx;
                self.paste_into(destination);
            }
            Action::Properties(paths) => self.show_item_properties(&paths),
            Action::OpenWith(path) => {
                if let Err(err) = winfinder_shell::open_with(&path) {
                    self.set_status(err);
                }
            }
            Action::ShellMenu { paths, background } => {
                if let Err(err) =
                    winfinder_shell::show_context_menu(&paths, background.as_deref(), (0, 0))
                {
                    self.set_status(err);
                }
                self.reload_pane(pane_idx);
            }
            Action::StartDrag(paths) => {
                self.active_pane = pane_idx;
                self.pending_drag = Some(paths);
            }
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.horizontal_wrapped(|ui| {
            ui.menu_button(RichText::new(crate::APP_TITLE).strong().size(15.0), |ui| {
                ui.label("Contact me");
                ui.hyperlink_to("youngtaek.leem@harman.com", "mailto:youngtaek.leem@harman.com");
            });
            ui.add_space(3.0);
            ui.separator();

            if icon_button(ui, Icon::NewFolder, "새 폴더 (Ctrl/Cmd+N)", false).clicked() {
                self.start_new_folder();
            }
            if icon_button(ui, Icon::Rename, "이름 변경 (F2)", false).clicked() {
                self.start_rename();
            }
            if icon_button(ui, Icon::Delete, "삭제 (Delete)", false).clicked() {
                self.start_delete();
            }

            ui.separator();
            for preset in LayoutPreset::all() {
                let icon = match preset {
                    LayoutPreset::One => Icon::LayoutOne,
                    LayoutPreset::OneByTwo => Icon::LayoutTwo,
                    LayoutPreset::TwoByTwo => Icon::LayoutFour,
                };
                if icon_button(ui, icon, preset.label(), self.preset == preset).clicked() {
                    self.preset = preset;
                    self.active_pane = self.active_pane.min(preset.pane_count() - 1);
                    self.dirty = true;
                }
            }

            ui.separator();
            if icon_button(ui, Icon::Preview, "미리보기 (Space)", self.preview.open).clicked() {
                self.toggle_preview(ui.ctx());
            }
            if let Some(path) = self.panes[self.active_pane]
                .active_tab()
                .history
                .current()
                .cloned()
            {
                let favorite = self
                    .favorites
                    .iter()
                    .any(|root| winfinder_search::same_path(root, &path));
                if ui
                    .add_enabled(!favorite, egui::Button::new("☆ 즐겨찾기 추가"))
                    .clicked()
                    && path.is_dir()
                {
                    self.favorites.push(path.clone());
                    self.dirty = true;
                }
                let registered = self
                    .search_folders
                    .iter()
                    .any(|root| winfinder_search::same_path(root, &path));
                if ui
                    .add_enabled(
                        self.save_enabled && !registered,
                        egui::Button::new("검색 폴더 추가"),
                    )
                    .clicked()
                {
                    self.add_search_folder(path);
                }
            }
            if ui.button("파일 검색").clicked() {
                self.search.open_files();
            }
            if ui.button("문서 내용 검색").clicked() {
                self.search.open_content();
            }
            if ui.button("메일 검색").clicked() {
                self.search.open_mail();
            }
            #[cfg(windows)]
            if self.save_enabled {
                ui.menu_button("검색 설정", |ui| {
                    if ui
                        .checkbox(&mut self.search_tray, "닫을 때 트레이에 유지")
                        .changed()
                    {
                        self.tray.set_enabled(self.search_tray);
                        self.dirty = true;
                    }
                });
            }

            ui.menu_button("단축키", |ui| {
                for (keys, action) in [
                    ("Space / Esc", "미리보기 열기 / 닫기"),
                    ("미리보기 ← / →", "자동 / 텍스트 / Binary HEX 전환"),
                    ("↑ / ↓", "선택 이동"),
                    ("Shift + ↑ / ↓", "선택 범위 확장"),
                    ("문자 입력", "이름 찾기"),
                    ("Enter / Ctrl + O", "선택 항목 열기"),
                    ("F2", "이름 변경"),
                    ("Alt + ← / →", "뒤로 / 앞으로"),
                    ("Alt + ↑ / Backspace", "상위 폴더"),
                    ("Alt + ↓", "선택한 폴더로 이동"),
                    ("Alt + Enter", "속성"),
                    ("Ctrl + T / W", "새 탭 / 탭 닫기"),
                    ("Ctrl + Tab / Ctrl + Shift + Tab", "다음 / 이전 탭"),
                    ("Ctrl + ← / →", "이전 / 다음 탭"),
                    ("Ctrl + 1..4", "패널 포커스"),
                    ("Ctrl + N / Ctrl + Shift + N", "새 폴더"),
                    ("Ctrl + L / Alt + D", "주소 편집"),
                    ("Ctrl + Shift + F", "파일 검색"),
                    ("F5", "새로 고침"),
                    ("Ctrl + A", "전체 선택"),
                    ("Ctrl + C / X / V", "복사 / 잘라내기 / 붙여넣기"),
                    ("Delete / Shift + Delete", "휴지통 삭제 / 영구 삭제"),
                ] {
                    ui.label(format!("{keys}  —  {action}"));
                }
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (icon, tooltip) = match self.theme {
                    Theme::Light => (Icon::Moon, "다크 테마로 전환"),
                    Theme::Dark => (Icon::Sun, "라이트 테마로 전환"),
                };
                if icon_button(ui, icon, tooltip, false).clicked() {
                    self.toggle_theme(ui.ctx());
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        let rect = ui.available_rect_before_wrap();
        let gap = 6.0;
        let available = (rect.height() - 2.0 * gap).max(1.0);
        let minimum = (48.0 / available).min(0.30);
        let first = self.sidebar_splits[0].clamp(minimum, 1.0 - minimum * 2.0);
        let second = self.sidebar_splits[1].clamp(first + minimum, 1.0 - minimum);
        let edges = [
            rect.top() + available * first,
            rect.top() + available * second + gap,
        ];
        for (index, top) in edges.into_iter().enumerate() {
            let handle = Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), top + gap));
            let response = ui.interact(
                handle,
                ui.scope_id().with(("sidebar-split", index)),
                Sense::drag(),
            );
            if response.dragged()
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let offset = (pointer.y - rect.top() - gap * (index as f32 + 0.5)) / available;
                self.sidebar_splits = if index == 0 {
                    [offset.clamp(minimum, second - minimum), second]
                } else {
                    [first, offset.clamp(first + minimum, 1.0 - minimum)]
                };
                self.dirty = true;
            }
            paint_split_handle(ui, &response, false);
        }
        let [first_edge, second_edge] = edges;
        let mut scroll_style = ui.spacing().scroll;
        scroll_style.floating = false;
        let delete_right = rect.right() - scroll_style.allocated_width();
        let section =
            |top, bottom| Rect::from_min_max(pos2(rect.left(), top), pos2(rect.right(), bottom));
        sidebar_section(
            ui,
            "favorites",
            section(rect.top(), first_edge),
            "즐겨찾기",
            |ui| {
                for (label, path) in quick_access() {
                    if ui
                        .add(
                            egui::Button::selectable(false, (label, egui::Atom::grow())).truncate(),
                        )
                        .clicked()
                    {
                        let active = self.active_pane;
                        self.navigate(ui.ctx(), active, path);
                    }
                }
                for path in self.favorites.clone() {
                    let (open, remove) =
                        saved_folder_row(ui, &path, delete_right, true, "즐겨찾기 해제");
                    if open.clicked() {
                        self.navigate(ui.ctx(), self.active_pane, path.clone());
                    }
                    if remove.clicked() {
                        self.favorites.retain(|favorite| favorite != &path);
                        self.dirty = true;
                    }
                }
            },
        );
        sidebar_section(
            ui,
            "search-folders",
            section(first_edge + gap, second_edge),
            "검색 폴더",
            |ui| {
                for path in self.search_folders.clone() {
                    let (open, remove) = saved_folder_row(
                        ui,
                        &path,
                        delete_right,
                        self.save_enabled,
                        "검색 폴더 해제",
                    );
                    if open.clicked() {
                        self.navigate(ui.ctx(), self.active_pane, path.clone());
                    }
                    if remove.clicked() {
                        self.remove_search_folder(&path);
                    }
                }
            },
        );
        sidebar_section(
            ui,
            "drives",
            section(second_edge + gap, rect.bottom()),
            "드라이브",
            |ui| {
                let current = self.panes[self.active_pane].active_tab().history.current();
                if let Some(path) = self.drive_tree.show(ui, current.map(PathBuf::as_path)) {
                    self.navigate(ui.ctx(), self.active_pane, path);
                }
            },
        );
    }

    fn add_search_folder(&mut self, path: PathBuf) {
        let path = match winfinder_search::normalize_root(&path) {
            Ok(path) => path,
            Err(err) => {
                self.set_status(format!("검색 폴더 추가 실패 · {err}"));
                return;
            }
        };
        if self
            .search_folders
            .iter()
            .any(|root| winfinder_search::same_path(root, &path))
        {
            return;
        }
        self.search_folders.push(path);
        self.set_status("검색 폴더를 추가했습니다");
        self.update_search_folders();
    }

    fn remove_search_folder(&mut self, path: &Path) {
        let Some(index) = self
            .search_folders
            .iter()
            .position(|root| winfinder_search::same_path(root, path))
        else {
            return;
        };
        self.search_folders.remove(index);
        self.set_status("검색 폴더를 해제했습니다");
        self.update_search_folders();
    }

    fn update_search_folders(&mut self) {
        // Persist the authorization boundary before updating the UI search engine.
        // On failure restore the durable policy instead of leaving MCP with a wider scope.
        if self.save_enabled {
            if let Err(error) = self.build_session().save() {
                self.search_folders = winfinder_core::Session::load().map(|s|s.search_folders).unwrap_or_default();
                self.set_status(format!("검색 폴더 설정을 저장하지 못했습니다: {error}"));
                return;
            }
        }
        self.search.set_roots(&self.search_folders);
        if let Some(target) = &self.preview.search_target {
            if !self
                .search_folders
                .iter()
                .any(|root| winfinder_search::contains(root, target.path()))
            {
                self.close_preview();
            } else if let search_ui::PreviewTarget::Pst {
                location, query, ..
            } = target
            {
                self.search
                    .request_pst_preview(location.clone(), query.clone());
            }
        }
        self.dirty = true;
    }

    #[cfg(windows)]
    fn poll_search_tray(&mut self, ctx: &egui::Context) {
        use crate::search_tray::Event;
        while let Some(event) = self.tray.event() {
            match event {
                Event::Search => self.search.open_files(),
                Event::Show => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Event::Exit => {
                    self.tray_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Event::IconError => {
                    self.set_status("Windows 알림 영역에 아이콘을 표시할 수 없습니다")
                }
            }
        }
        if !self.tray_exit
            && self.search_tray
            && self.tray.active()
            && ctx.input(|input| input.viewport().close_requested())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            if self.dirty {
                self.save_now();
            }
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let palette = Palette::from_visuals(ui.visuals());
        let size = vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
            let pane = &self.panes[self.active_pane];
            let tab = pane.active_tab();
            #[cfg(windows)]
            let audio_progress = self.audio_transfer.as_ref().map(|job| match job.progress {
                AudioProgress::Encrypting(percent) => format!("암호화 WAV 생성 중 · {percent}%"),
                AudioProgress::FindingStart => "녹음에서 시작 신호 찾는 중".to_owned(),
                AudioProgress::FindingEnd => "녹음에서 종료 신호 찾는 중".to_owned(),
                AudioProgress::Recovering(percent) => format!("녹음 데이터 복원 중 · {percent}%"),
                AudioProgress::Authenticating => "복원 파일 인증 중".to_owned(),
            });
            #[cfg(not(windows))]
            let audio_progress: Option<String> = None;
            if self.operations > 0 || self.archives.is_extracting() || audio_progress.is_some() {
                ui.spinner();
            }
            let selected = tab.selection.len();
            let selection = if selected > 0 {
                format!(" · {selected}개 선택")
            } else {
                String::new()
            };
            ui.label(
                RichText::new(format!(
                    "{}개 항목{selection} · 탭 {}/{}",
                    tab.view.len(),
                    pane.active + 1,
                    tab_count(pane)
                ))
                .color(palette.text_weak)
                .size(11.0),
            );
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (text, color) = if let Some(text) = audio_progress {
                    (text, palette.accent)
                } else if let Some((message, _)) = &self.status {
                    (message.clone(), palette.accent)
                } else if self.archives.is_extracting() {
                    ("압축을 푸는 중입니다".to_owned(), palette.accent)
                } else if let Some(error) = &tab.error {
                    (error.clone(), palette.danger)
                } else {
                    let path = tab
                        .history
                        .current()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default();
                    (path, palette.text_weak)
                };
                ui.add(egui::Label::new(RichText::new(&text).color(color)).truncate())
                    .on_hover_text(text);
            });
        });
    }

    fn grid(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect().intersect(ui.clip_rect());
        let cols = self.preset.columns();
        let rows = self.preset.rows();
        let (column_rects, x_handle) =
            split_axis(rect, cols, PANE_GAP, self.split_x, MIN_PANE_WIDTH, true);
        let row_extras = self.applied_tab_scrollbar_rows(ui.ctx());
        let mut base_rect = rect;
        base_rect.max.y -= row_extras.iter().sum::<f32>();
        let (mut row_rects, y_handle) = split_axis(
            base_rect,
            rows,
            PANE_GAP,
            self.split_y,
            MIN_PANE_HEIGHT,
            false,
        );
        // Grow the row that owns the bar so its tabs stay under the pointer.
        let mut added = 0.0;
        for (row, extra) in row_rects.iter_mut().zip(row_extras) {
            *row = row.translate(vec2(0.0, added));
            row.max.y += extra;
            added += extra;
        }
        let mut split_changed = false;

        if let Some(handle_rect) = x_handle {
            let response = ui.interact(
                handle_rect,
                ui.make_persistent_id("winfinder-split-x"),
                Sense::drag(),
            );
            if update_split_ratio(
                &mut self.split_x,
                &response,
                rect,
                PANE_GAP,
                MIN_PANE_WIDTH,
                true,
            ) {
                split_changed = true;
            }
            paint_split_handle(ui, &response, true);
        }
        if let Some(handle_rect) = y_handle.map(|rect| rect.translate(vec2(0.0, row_extras[0]))) {
            let response = ui.interact(
                handle_rect,
                ui.make_persistent_id("winfinder-split-y"),
                Sense::drag(),
            );
            if update_split_ratio(
                &mut self.split_y,
                &response,
                base_rect.translate(vec2(0.0, row_extras[0])),
                PANE_GAP,
                MIN_PANE_HEIGHT,
                false,
            ) {
                split_changed = true;
            }
            paint_split_handle(ui, &response, false);
        }
        if split_changed {
            self.dirty = true;
        }

        for index in 0..self.preset.pane_count() {
            let col = index % cols;
            let row = index / cols;
            let cell = Rect::from_min_max(
                pos2(column_rects[col].left(), row_rects[row].top()),
                pos2(column_rects[col].right(), row_rects[row].bottom()),
            );
            let active = index == self.active_pane;
            let palette = Palette::from_visuals(ui.visuals());
            ui.painter().rect_filled(
                cell,
                6.0,
                if active {
                    palette.pane_active
                } else {
                    palette.pane_inactive
                },
            );
            ui.painter().rect_stroke(
                cell,
                6.0,
                Stroke::new(
                    if active { 1.8 } else { 1.0 },
                    if active {
                        palette.accent
                    } else {
                        palette.pane_border
                    },
                ),
                StrokeKind::Inside,
            );

            let mut child = ui.new_child(
                UiBuilder::new()
                    .id_salt(("pane", index))
                    .max_rect(cell.shrink(5.0))
                    .layout(Layout::top_down(Align::Min)),
            );
            let bounds = child.max_rect();
            child.set_clip_rect(bounds.intersect(ui.clip_rect()));
            for tab in &mut self.panes[index].tabs {
                tab.content_rect = Rect::NOTHING;
            }
            self.pane_ui(&mut child, index);
        }
        let mut scrollbar_rows = [0.0; 2];
        for (extra, row) in scrollbar_rows
            .iter_mut()
            .zip(self.panes[..self.preset.pane_count()].chunks(cols))
        {
            *extra = row
                .iter()
                .filter_map(|pane| pane.tab_scroll.scrollbar.map(|rect| rect.height()))
                .fold(0.0_f32, f32::max);
        }
        self.resize_for_tab_scrollbars(ui.ctx(), scrollbar_rows);
    }

    fn pane_ui(&mut self, ui: &mut Ui, pane_index: usize) {
        let clicked_inside = ui.ctx().pointer_latest_pos().is_some_and(|pos| {
            ui.max_rect().contains(pos) && ui.ctx().input(|input| input.pointer.any_click())
        });
        if clicked_inside {
            self.active_pane = pane_index;
        }

        let bounds = ui.max_rect();
        let command_height = ui.spacing().interact_size.y + 6.0;
        let command_top = (bounds.bottom() - command_height).max(bounds.top());
        let files_rect = Rect::from_min_max(bounds.min, pos2(bounds.right(), command_top));
        let command_rect = Rect::from_min_max(pos2(bounds.left(), command_top), bounds.max);
        let mut files_ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("pane-files", pane_index))
                .max_rect(files_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        files_ui.set_clip_rect(files_rect.intersect(ui.clip_rect()));
        let drop_hover = self.drop_hover.clone();
        let cut_paths = self
            .clipboard
            .as_ref()
            .filter(|clipboard| clipboard.cut)
            .into_iter()
            .flat_map(|clipboard| clipboard.paths.iter().map(PathBuf::as_path))
            .collect();
        let archive_parent = self.panes[pane_index]
            .active_tab()
            .history
            .current()
            .and_then(|path| self.archives.containing_folder(path));
        let (panes, thumbnails) = (&mut self.panes, &mut self.thumbnails);
        let mut actions = pane_contents(
            &mut files_ui,
            &mut panes[pane_index],
            pane_index,
            drop_hover.as_ref(),
            thumbnails,
            &cut_paths,
            archive_parent,
        );
        let pane = &mut panes[pane_index];
        let mut command_ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("pane-command", pane_index))
                .max_rect(command_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        command_ui.set_clip_rect(command_rect.intersect(ui.clip_rect()));
        command_ui.horizontal(|ui| {
            ui.label("CMD >");
            let button_width = 42.0;
            let input_width =
                (ui.available_width() - button_width - ui.spacing().item_spacing.x).max(20.0);
            let id = ui.make_persistent_id(("command", pane_index));
            let directory = pane.tabs[pane.active].history.current();
            let response = pane
                .command
                .show(ui, id, input_width, directory.map(PathBuf::as_path));
            let enter = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
            let run = ui
                .add_enabled(
                    !pane.command.text.trim().is_empty(),
                    egui::Button::new("실행").min_size(vec2(button_width, 0.0)),
                )
                .clicked();
            if (enter || run)
                && !pane.command.text.trim().is_empty()
                && let Some(path) = directory
            {
                actions.push(Action::RunCommand(path.clone(), pane.command.text.clone()));
            }
        });
        let ctx = ui.ctx().clone();
        for action in actions {
            self.apply_action(&ctx, pane_index, action);
        }
    }

    #[allow(deprecated)]
    fn preview_window(&mut self, ctx: &egui::Context) {
        let mut open = self.preview.open;
        let focus_requested = std::mem::take(&mut self.preview.focus_requested);
        let shell_find_requested = self.preview.shell_find_requested.swap(false, Ordering::AcqRel);
        let mut file_steps = std::mem::take(&mut *self.preview.shell_navigation.lock().unwrap());
        let shell_navigation_requested = !file_steps.is_empty();
        let mut shell_rect = None;
        let current_format = self.preview.format;
        let mut requested_format = None;
        let mut requested_open_with = None;
        let mut requested_launch = None;
        let title = match &self.preview.search_target {
            Some(search_ui::PreviewTarget::Pst { title, .. }) => title.clone(),
            _ => self
                .preview
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "미리보기".to_string()),
        };

        let (viewport_key, viewport_title) = if self.preview.mail_reader {
            ("winfinder-mail-reader", mail_reader_title())
        } else {
            (
                "winfinder-preview",
                format!("winFinder Preview - {}", std::process::id()),
            )
        };
        let mut builder = egui::ViewportBuilder::default()
            .with_title(&viewport_title)
            .with_inner_size(self.preview.initial_size.unwrap_or(vec2(570.0, 760.0)))
            .with_active(!self.preview.mail_reader)
            .with_resizable(true);
        if let Some(position) = self.preview.initial_position {
            builder = builder.with_position(position);
        }
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of(viewport_key),
            builder,
            |ui, class| {
                if focus_requested && class != egui::ViewportClass::EmbeddedWindow {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                if open {
                    ui.input_mut(route_text_clipboard);
                }
                if ui.input(|input| input.viewport().close_requested())
                    || (ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
                        && !self.cancel_cut())
                {
                    open = false;
                }
                if open && self.preview.origin.is_some() {
                    preview_navigation::take_arrow_keys(ui.ctx(), &mut file_steps);
                } else {
                    file_steps.clear();
                }
                if open && !ui.ctx().text_edit_focused()
                    && !matches!(self.preview.search_target, Some(search_ui::PreviewTarget::Pst { .. }))
                    && self.preview.path.as_deref().is_some_and(supports_format_shortcuts)
                {
                    let direction = ui.input_mut(|input| {
                        if input.modifiers != Modifiers::NONE { return 0; }
                        if input.consume_key(Modifiers::NONE, Key::ArrowLeft) { -1 }
                        else if input.consume_key(Modifiers::NONE, Key::ArrowRight) { 1 }
                        else { 0 }
                    });
                    if direction != 0 {
                        requested_format = Some(current_format.step(direction));
                    }
                }
                egui::CentralPanel::default().show_inside(ui, |ui| {
                    ui.heading(&title);

                    let path = self.preview.path.clone();
                    if let Some(path) = &path {
                        ui.label(
                            RichText::new(path.display().to_string())
                                .color(Color32::from_gray(140))
                                .size(11.0),
                        );
                        ui.separator();
                    }
                    if let Some(search_ui::PreviewTarget::Pst { location, .. }) =
                        &self.preview.search_target
                    {
                        if open {
                            self.search.show_pst_preview(ui, location);
                        }
                        return;
                    }
                    let cache = &mut self.cm_cache;
                    let PreviewState {
                        content,
                        large_text,
                        text_filter,
                        find_panel,
                        blf,
                        large_hex,
                        texture,
                        audio,
                        wav,
                        video,
                        video_error,
                        shell_pending,
                        shell_error,
                        zoom_steps,
                        ..
                    } = &mut self.preview;

                    let runtime_error = video.as_ref().and_then(|player| player.error());
                    if let Some(player) = video.as_ref()
                        && let Some(frame) = player.take_frame()
                    {
                        let image = egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width as usize, frame.height as usize],
                            &frame.rgba,
                        );
                        if let Some(texture) = texture {
                            texture.set(image, TextureOptions::LINEAR);
                        } else {
                            *texture = Some(ui.ctx().load_texture(
                                "preview:video",
                                image,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }

                    let office = path.as_deref().filter(|path| {
                        current_format == PreviewFormat::Automatic
                            && winfinder_search::supports_office_preview_search(path)
                            && !preview_requires_download(path)
                    });
                    let can_find = office.is_some() || self.pdf.active() || matches!(content,
                        Some(Preview::Hex { .. } | Preview::Text { .. } | Preview::LargeText { .. }
                            | Preview::Markdown(_) | Preview::CanLog { .. }));
                    if shell_find_requested && office.is_some() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                    let mut find = can_find && (shell_find_requested
                        || ui.input_mut(|input| input.consume_key(Modifiers::CTRL, Key::F)));
                    ui.horizontal_wrapped(|ui| {
                        for (format, label) in [
                            (PreviewFormat::Automatic, "자동"),
                            (PreviewFormat::Text, "텍스트"),
                            (PreviewFormat::Hex, "Binary HEX"),
                        ] {
                            if ui
                                .selectable_label(current_format == format, label)
                                .clicked()
                            {
                                requested_format = Some(format);
                            }
                        }
                        if can_find && ui.button("찾기").on_hover_text("Ctrl+F").clicked() {
                            find = true;
                        }
                        ui.separator();
                        let supports_zoom = !*shell_pending && !self.document_preview.active();
                        if !wav.active() {
                            ui.add_enabled_ui(supports_zoom, |ui| {
                                if ui
                                    .add_enabled(*zoom_steps > -2, egui::Button::new("−"))
                                    .on_hover_text("축소")
                                    .clicked()
                                {
                                    *zoom_steps = (*zoom_steps - 1).max(-2);
                                }
                                if ui
                                    .button(format!("{}%", 100 + *zoom_steps * 25))
                                    .on_hover_text("기본 크기 (100%)")
                                    .clicked()
                                {
                                    *zoom_steps = 0;
                                }
                                if ui
                                    .add_enabled(*zoom_steps < 8, egui::Button::new("+"))
                                    .on_hover_text("확대")
                                    .clicked()
                                {
                                    *zoom_steps = (*zoom_steps + 1).min(8);
                                }
                            });
                        }
                        if !supports_zoom {
                            ui.label("문서 배율은 핸들러에 따라 다름")
                                .on_hover_text(
                                    "Office 문서의 배율 조절 지원 여부는 미리보기 핸들러에 따라 다릅니다.",
                                );
                        }
                    });
                    let zoom = (100 + *zoom_steps * 25) as f32 / 100.0;
                    ui.separator();
                    if let Some(error) = shell_error.as_ref() {
                        ui.colored_label(Color32::from_rgb(240, 110, 110), error);
                    }
                    if let Some(path) = office {
                        find_panel.show(ui, "Office 추출 텍스트", find, || {
                            let path = path.to_owned();
                            Box::new(move |cancel| {
                                winfinder_search::extract_office_preview(&path, &|| {
                                    !cancel.load(Ordering::Relaxed)
                                }).map(Into::into)
                            })
                        });
                    }
                    if *shell_pending || self.document_preview.active() {
                        let status = shell_pending.then(|| {
                            let label = if self.document_preview.rendering() {
                                "문서 미리보기 로딩 중…"
                            } else {
                                "미리보기 준비 중…"
                            };
                            (label, None)
                        });
                        // Keep the native handler's bounds stable when the bar clears.
                        loading_bar(ui, status);
                        let rect = ui.available_rect_before_wrap();
                        shell_rect = Some((rect.intersect(ui.clip_rect()), ui.ctx().pixels_per_point()));
                        ui.allocate_rect(rect, Sense::hover());
                    } else if self.pdf.active() {
                        self.pdf.show(ui, zoom, find);
                    } else {
                        match content.as_ref() {
                            Some(Preview::Hex { .. }) => {
                                if let Some(view) = large_hex.as_mut() {
                                    view.show(ui, zoom, find);
                                } else {
                                    loading_bar(ui, Some(("HEX 미리보기 준비 중…", None)));
                                }
                            }
                            Some(Preview::LargeText { .. }) => {
                                if let Some(view) = large_text.as_mut() {
                                    let preview_ctx = ui.ctx().clone();
                                    view.show(ui, zoom, &preview_ctx, find);
                                } else {
                                    loading_bar(ui, Some(("대용량 텍스트 준비 중…", None)));
                                }
                            }
                            Some(Preview::Text {
                                text,
                                truncated,
                                encoding,
                            }) => {
                                if find {
                                    text_filter.open_search();
                                }
                                text_filter.controls(ui);
                                text_filter.start(ui.ctx(), || FilterSource::Small(text.as_str().into()));
                                if text_filter.active() {
                                    text_filter.show(ui, zoom, text.len() as u64, None);
                                    return;
                                }
                                if *truncated {
                                    ui.label(
                                        RichText::new("파일이 커서 앞부분만 표시합니다")
                                            .color(Color32::from_rgb(230, 180, 90)),
                                    );
                                }
                                ui.label(
                                    RichText::new(format!("encoding: {encoding}"))
                                        .color(Color32::from_gray(120))
                                        .size(10.0),
                                );
                                egui::ScrollArea::both().show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text.as_str())
                                                .monospace()
                                                .size(12.0 * zoom),
                                        )
                                        .selectable(true),
                                    );
                                });
                            }
                            Some(Preview::Markdown(markdown)) => {
                                find_panel.show(ui, "Markdown 원문", find, || {
                                    let text: Arc<str> = markdown.as_str().into();
                                    Box::new(move |_| Ok(text))
                                });
                                egui::ScrollArea::both().show(ui, |ui| {
                                    for font in ui.style_mut().text_styles.values_mut() {
                                        font.size *= zoom;
                                    }
                                    egui_commonmark::CommonMarkViewer::new()
                                        .show(ui, cache, markdown);
                                });
                            }
                            Some(Preview::CanLog { .. }) => {
                                if let Some(view) = blf.as_mut() {
                                    view.show(ui, zoom, find);
                                } else {
                                    loading_bar(ui, Some(("BLF 미리보기 준비 중…", None)));
                                }
                            }
                            Some(Preview::Image {
                                width,
                                height,
                                rgba: _,
                            })
                            | Some(Preview::Pdf { width, height, .. }) => {
                                if let Some(texture) = texture {
                                    let available = ui.available_size();
                                    let scale = (available.x / *width as f32)
                                        .min(available.y / *height as f32)
                                        .min(1.0);
                                    let size = vec2(
                                        *width as f32 * scale * zoom,
                                        *height as f32 * scale * zoom,
                                    );
                                    egui::ScrollArea::both().id_salt("preview-image").show(
                                        ui,
                                        |ui| {
                                            ui.add(
                                                egui::Image::from_texture(&*texture)
                                                    .fit_to_exact_size(size),
                                            );
                                        },
                                    );
                                } else {
                                    ui.label("이미지를 표시할 수 없습니다");
                                }
                            }
                            Some(Preview::Audio { info }) => {
                                ui.label(info);
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if let Some(player) = audio {
                                        if ui
                                            .button(if player.is_paused() {
                                                "재생"
                                            } else {
                                                "일시정지"
                                            })
                                            .clicked()
                                        {
                                            player.toggle();
                                        }
                                        if ui.button("정지").clicked() {
                                            player.stop();
                                        }
                                    } else {
                                        ui.label("오디오 장치를 사용할 수 없습니다");
                                    }
                                });
                                wav.show(ui);
                            }
                            Some(Preview::Video { info }) => {
                                ui.label(info);
                                if let Some(error) = video_error.as_ref().or(runtime_error.as_ref())
                                {
                                    ui.colored_label(Color32::from_rgb(240, 110, 110), error);
                                }
                                if let Some(texture) = texture {
                                    let available = ui.available_size();
                                    let width = texture.size()[0] as f32;
                                    let height = texture.size()[1] as f32;
                                    let scale =
                                        (available.x / width).min(available.y / height).min(1.0);
                                    let size = vec2(width * scale * zoom, height * scale * zoom);
                                    egui::ScrollArea::both()
                                        .id_salt("preview-video")
                                        .max_height((available.y - 45.0).max(40.0))
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Image::from_texture(&*texture)
                                                    .fit_to_exact_size(size),
                                            );
                                        });
                                } else if let Some(player) = video.as_ref()
                                    && !player.is_finished()
                                {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label("동영상을 준비하는 중입니다");
                                    });
                                }
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    if let Some(player) = video {
                                        if player.is_finished() {
                                            ui.label("재생 완료");
                                        } else if ui
                                            .button(if player.is_paused() {
                                                "재생"
                                            } else {
                                                "일시정지"
                                            })
                                            .clicked()
                                        {
                                            player.toggle();
                                        }
                                    }
                                    if let Some(path) = &path
                                        && ui.button("기본 앱으로 열기").clicked()
                                    {
                                        requested_launch = Some(path.clone());
                                    }
                                });
                            }
                            Some(Preview::Info { kind, info }) => {
                                ui.label(RichText::new(kind).strong());
                                ui.label(info);
                                ui.label(
                                    "지원되지 않는 형식입니다. 위에서 미리보기 방식을 선택하세요.",
                                );
                                if ui.button("연결 프로그램 선택").clicked() {
                                    requested_open_with = path.clone();
                                }
                            }
                            Some(Preview::Error(error)) => {
                                ui.colored_label(Color32::from_rgb(240, 110, 110), error);
                            }
                            None => loading_bar(ui, Some(("미리보기 로딩 중…", None))),
                        }
                    }
                });
                if !self.launches.is_empty() || self.preview.content.is_none() || self.preview.shell_pending {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Progress);
                    ui.ctx().request_repaint_after(Duration::from_millis(16));
                }
            },
        );
        if open && self.step_preview(ctx, &file_steps) {
            self.preview.focus_requested = shell_navigation_requested;
            return;
        }
        if open && requested_format.is_none() && self.dialog.is_none() {
            if let Some((rect, scale)) = shell_rect {
                let bounds = (
                    (rect.min.x * scale).round() as i32,
                    (rect.min.y * scale).round() as i32,
                    (rect.width() * scale).round() as i32,
                    (rect.height() * scale).round() as i32,
                );
                if bounds.2 > 0 && bounds.3 > 0 {
                    self.update_document_preview(ctx, bounds, viewport_title);
                }
            }
        } else {
            self.document_preview.update((0, 0, 1, 1), false);
        }

        if let Some(format) = requested_format {
            self.set_preview_format(ctx, format);
        }
        if let Some(path) = requested_launch {
            self.launch_file(path);
        }
        if let Some(path) = requested_open_with
            && let Err(err) = winfinder_shell::open_with(&path)
        {
            self.set_status(err);
        }

        if open && requested_format.is_none() {
            self.pdf.schedule();
        }
        self.preview.open = open;
        if !open {
            self.close_preview();
        } else if let Some(player) = self.preview.video.as_ref()
            && !player.is_finished()
            && !player.is_paused()
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    fn update_document_preview(
        &mut self,
        ctx: &egui::Context,
        bounds: (i32, i32, i32, i32),
        viewport_title: String,
    ) {
        if self.document_preview.prepared() {
            self.document_preview.update(bounds, true);
            return;
        }
        if self.document_preview.active() {
            return;
        }
        let (Some(path), Some(requested_at)) =
            (&self.preview.path, self.preview.shell_requested_at)
        else {
            return;
        };
        if self.preview.shell_debounce
            && let Some(remaining) = Duration::from_millis(150).checked_sub(requested_at.elapsed())
        {
            ctx.request_repaint_after(remaining);
            return;
        }
        if preview_requires_download(path) {
            self.preview.shell_pending = false;
            self.preview.content = Some(Preview::Error(PREVIEW_ONLINE_ONLY.to_string()));
            ctx.request_repaint();
            return;
        }
        let close_requested = self.preview.shell_close_requested.clone();
        let repaint = ctx.clone();
        let on_close = Arc::new(move || {
            close_requested.store(true, Ordering::Release);
            repaint.request_repaint();
        });
        let on_find = winfinder_search::supports_office_preview_search(path).then(|| {
            let requested = self.preview.shell_find_requested.clone();
            let repaint = ctx.clone();
            let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                requested.store(true, Ordering::Release);
                repaint.request_repaint();
            });
            callback
        });
        let on_navigate = self.preview.origin.is_some().then(|| {
            let steps = self.preview.shell_navigation.clone();
            let repaint = ctx.clone();
            let callback: winfinder_shell::PreviewNavigationCallback = Arc::new(move |next| {
                let step = if next {
                    PreviewDirection::Next
                } else {
                    PreviewDirection::Previous
                };
                steps.lock().unwrap().push(step);
                repaint.request_repaint();
            });
            callback
        });
        if std::env::var_os("WINFINDER_PREVIEW_TIMING").is_some() {
            eprintln!(
                "preview timing: request to dispatch={:.1}ms",
                requested_at.elapsed().as_secs_f64() * 1000.0
            );
        }
        self.document_preview.start(
            path.clone(), bounds, viewport_title, on_close, on_find, on_navigate,
        );
    }

    fn shell_preview_failed(&mut self, error: String) {
        self.document_preview.close();
        self.preview.shell_pending = false;
        self.preview.shell_error = Some(error);
        if let Some(path) = self.preview.path.clone() {
            let _ = self
                .preview_tx
                .send((self.preview.generation, path, PreviewFormat::Automatic));
        }
    }

    fn build_session(&self) -> winfinder_core::Session {
        let mut session = winfinder_core::Session {
            version: winfinder_core::state::STATE_VERSION,
            window: self.window_state.clone(),
            theme: self.theme,
            preset: self.preset,
            split_x: self.split_x,
            split_y: self.split_y,
            active_pane: self.active_pane,
            panes: Vec::new(),
            favorites: self.favorites.clone(),
            search_folders: self.search_folders.clone(),
            sidebar_splits: self.sidebar_splits,
            search_tray: self.search_tray,
        };
        for pane in &self.panes {
            let tabs: Vec<TabState> = pane
                .tabs
                .iter()
                .take(winfinder_core::MAX_TABS_PER_PANE)
                .map(|tab| {
                    let mut state = tab.to_state();
                    let original = state.history.current().cloned();
                    state
                        .history
                        .retain(|path| !self.archives.is_temporary(path));
                    if let Some(path) = original.filter(|path| self.archives.is_temporary(path)) {
                        if state.history.current().is_none() {
                            state.history =
                                History::new(self.archives.persistent_folder(&path).to_owned());
                        }
                        state.selection.clear();
                        state.selected = None;
                        state.scroll = 0.0;
                    }
                    state
                })
                .collect();
            session.panes.push(winfinder_core::PaneState {
                tabs,
                active_tab: pane.active.min(pane.tabs.len().saturating_sub(1)),
            });
        }
        session
            .favorites
            .retain(|path| !self.archives.is_temporary(path));
        session
            .search_folders
            .retain(|path| !self.archives.is_temporary(path));
        session.normalize();
        session
    }

    fn save_now(&mut self) {
        if !self.save_enabled {
            self.dirty = false;
            self.last_save = Instant::now();
            return;
        }
        match self.build_session().save() {
            Ok(()) => {
                self.dirty = false;
                self.last_save = Instant::now();
            }
            Err(err) => {
                self.set_status(format!("상태 저장 실패: {err}"));
                self.last_save = Instant::now();
            }
        }
    }

    fn update_window_state(&mut self, ctx: &egui::Context) {
        ctx.input(|input| {
            let viewport = input.viewport();
            if let Some(maximized) = viewport.maximized {
                self.window_state.maximized = maximized;
            }
            if self.window_state.maximized
                || viewport.minimized == Some(true)
                || viewport.fullscreen == Some(true)
            {
                return;
            }
            if let Some(rect) = viewport.inner_rect {
                self.window_state.width = rect.width();
                // A viewport command can take a frame to update the reported size.
                if !self.tab_scrollbar_resize.is_some_and(|(previous, target)| {
                    (rect.height() - previous).abs() < 0.5 && (rect.height() - target).abs() >= 0.5
                }) {
                    self.tab_scrollbar_resize = None;
                    self.window_state.height =
                        rect.height() - self.tab_scrollbar_window_rows.iter().sum::<f32>();
                }
            }
            if let Some(rect) = viewport.outer_rect {
                self.window_state.position = Some([rect.min.x, rect.min.y]);
            }
        });
    }

    fn applied_tab_scrollbar_rows(&self, ctx: &egui::Context) -> [f32; 2] {
        let expected =
            self.window_state.height + self.tab_scrollbar_window_rows.iter().sum::<f32>();
        if !self.window_state.maximized
            && ctx.input(|input| {
                input.viewport().fullscreen != Some(true)
                    && input
                        .viewport()
                        .inner_rect
                        .is_some_and(|rect| (rect.height() - expected).abs() < 0.5)
            })
        {
            self.tab_scrollbar_window_rows
        } else {
            [0.0; 2]
        }
    }

    fn resize_for_tab_scrollbars(&mut self, ctx: &egui::Context, rows: [f32; 2]) {
        if rows == self.tab_scrollbar_window_rows || self.window_state.maximized {
            return;
        }
        let inner_rect = ctx.input(|input| {
            let viewport = input.viewport();
            if viewport.minimized == Some(true) || viewport.fullscreen == Some(true) {
                None
            } else {
                viewport.inner_rect
            }
        });
        if let Some(rect) = inner_rect {
            // Keep the saved height independent of transient tab scrollbar space.
            let target = self.window_state.height + rows.iter().sum::<f32>();
            self.tab_scrollbar_window_rows = rows;
            if (rect.height() - target).abs() >= 0.5 || self.tab_scrollbar_resize.is_some() {
                self.tab_scrollbar_resize = Some((rect.height(), target));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(rect.width(), target)));
            }
        }
    }
}

impl eframe::App for WinFinderApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.update_window_state(&ctx);
        if self
            .status
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= STATUS_TTL)
        {
            self.status = None;
        }
        self.poll_events(&ctx);
        self.update_clipboard();
        #[cfg(windows)]
        self.poll_search_tray(&ctx);
        if ctx.input_mut(|input| input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::F)) {
            self.search.open_files();
        }
        if ctx.egui_wants_keyboard_input() {
            ctx.input_mut(route_text_clipboard);
        }
        self.handle_shortcuts(&ctx);
        self.refresh_visible_panes(&ctx);

        egui::Panel::top("winfinder-top").show(ui, |ui| {
            self.top_bar(ui);
        });
        sidebar_panel(ui, |ui| self.sidebar(ui));
        egui::Panel::bottom("winfinder-status").show(ui, |ui| {
            self.status_bar(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            self.grid(ui);
        });
        let current = self.panes[self.active_pane].active_tab().history.current();
        if !self.drive_tree.follows(current.map(PathBuf::as_path)) {
            ctx.request_repaint();
        }

        for action in self.search.show(&ctx, !self.search_folders.is_empty(), !self.launches.is_empty()) {
            match action {
                search_ui::Action::Navigate(path) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    self.navigate(&ctx, self.active_pane, path);
                }
                search_ui::Action::Open(path) => self.open_path(&ctx, self.active_pane, path),
                search_ui::Action::Properties(path) => {
                    self.show_item_properties(std::slice::from_ref(&path));
                }
                search_ui::Action::Preview(target, origin) => {
                    self.show_search_preview(&ctx, target, Some(origin), false);
                }
                search_ui::Action::ReadMail(target) => {
                    self.show_search_preview(&ctx, target, None, true);
                }
                search_ui::Action::Status(message) => self.set_status(message),
            }
        }
        if self.preview.open {
            self.preview_window(&ctx);
        }
        if self.dialog.is_some() {
            self.dialog_window(&ctx);
        }
        self.update_launch_cursor(&ctx);
        self.publish_drop_layout(&ctx);
        if let Some(paths) = self.pending_drag.take() {
            if let Err(err) = winfinder_shell::start_drag(&paths) {
                self.set_status(err);
            }
            self.reload_active();
            ctx.request_repaint();
        }

        if self.dirty && self.last_save.elapsed() >= SAVE_DEBOUNCE {
            self.save_now();
        }
        if self.status.is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_now();
        self.close_preview();
        winfinder_shell::shutdown();
    }
}

fn saved_folder_row(
    ui: &mut Ui,
    path: &Path,
    right: f32,
    can_remove: bool,
    remove_hint: &str,
) -> (Response, Response) {
    ui.horizontal(|ui| {
        let label = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let button = ui.spacing().interact_size.y;
        let width = (right - ui.cursor().left() - button - ui.spacing().item_spacing.x).max(0.0);
        let open = ui
            .add_sized(
                [width, button],
                egui::Button::selectable(false, (label, egui::Atom::grow())).truncate(),
            )
            .on_hover_text(path.to_string_lossy());
        let remove = ui
            .add_enabled(
                can_remove,
                egui::Button::new("×")
                    .small()
                    .min_size(vec2(button, button)),
            )
            .on_hover_text(remove_hint);
        (open, remove)
    })
    .inner
}

fn sidebar_section(
    ui: &mut Ui,
    id: &str,
    bounds: Rect,
    title: &str,
    contents: impl FnOnce(&mut Ui),
) {
    let mut section = ui.new_child(UiBuilder::new().id_salt(id).max_rect(bounds));
    section.shrink_clip_rect(bounds);
    section.add_space(3.0);
    section.strong(title);
    if id != "drives" {
        section.spacing_mut().scroll.floating = false;
    }
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(&mut section, contents);
}

fn sidebar_panel(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui)) -> egui::InnerResponse<()> {
    egui::Panel::left("winfinder-sidebar")
        .resizable(true)
        .default_size(190.0)
        .show(ui, |ui| {
            // The panel saves its measured width. Give it the allotted bounds
            // so long tree rows cannot move the resize handle.
            let bounds = ui.available_rect_before_wrap();
            let mut content = ui.new_child(
                UiBuilder::new()
                    .id_salt("sidebar-contents")
                    .max_rect(bounds),
            );
            content.shrink_clip_rect(bounds);
            add_contents(&mut content);
            ui.advance_cursor_after_rect(bounds);
        })
}

fn scroll_to_show_row(index: usize, scroll: f32, viewport_height: f32, row_pitch: f32) -> f32 {
    let row_top = index as f32 * row_pitch;
    let row_bottom = row_top + row_pitch;
    let viewport_height = viewport_height.max(row_pitch);

    if row_top < scroll {
        row_top
    } else if row_bottom > scroll + viewport_height {
        row_bottom - viewport_height
    } else {
        scroll
    }
}

fn split_axis(
    rect: Rect,
    count: usize,
    gap: f32,
    ratio: f32,
    min_extent: f32,
    horizontal: bool,
) -> (Vec<Rect>, Option<Rect>) {
    if count < 2 {
        return (vec![rect], None);
    }

    let extent = if horizontal {
        rect.width()
    } else {
        rect.height()
    };
    let available = (extent - gap).max(1.0);
    let min_ratio = (min_extent / available).clamp(0.0, 0.45);
    let ratio = ratio.clamp(min_ratio, 1.0 - min_ratio);
    let first_extent = available * ratio;

    let (first, second, handle) = if horizontal {
        let split = rect.left() + first_extent;
        (
            Rect::from_min_max(rect.min, pos2(split, rect.bottom())),
            Rect::from_min_max(pos2(split + gap, rect.top()), rect.max),
            Rect::from_min_max(pos2(split, rect.top()), pos2(split + gap, rect.bottom())),
        )
    } else {
        let split = rect.top() + first_extent;
        (
            Rect::from_min_max(rect.min, pos2(rect.right(), split)),
            Rect::from_min_max(pos2(rect.left(), split + gap), rect.max),
            Rect::from_min_max(pos2(rect.left(), split), pos2(rect.right(), split + gap)),
        )
    };

    (vec![first, second], Some(handle))
}

fn update_split_ratio(
    ratio: &mut f32,
    response: &egui::Response,
    rect: Rect,
    gap: f32,
    min_extent: f32,
    horizontal: bool,
) -> bool {
    if response.dragged()
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let extent = if horizontal {
            rect.width()
        } else {
            rect.height()
        };
        let available = (extent - gap).max(1.0);
        let min_ratio = (min_extent / available).clamp(0.0, 0.45);
        let offset = if horizontal {
            pointer.x - rect.left()
        } else {
            pointer.y - rect.top()
        };
        *ratio = (offset / available).clamp(min_ratio, 1.0 - min_ratio);
        true
    } else {
        false
    }
}

fn paint_split_handle(ui: &Ui, response: &egui::Response, horizontal: bool) {
    if response.hovered() || response.dragged() {
        ui.ctx().set_cursor_icon(if horizontal {
            egui::CursorIcon::ResizeHorizontal
        } else {
            egui::CursorIcon::ResizeVertical
        });
    }

    let palette = Palette::from_visuals(ui.visuals());
    let color = if response.dragged() {
        palette.accent
    } else if response.hovered() {
        palette.splitter_hover
    } else {
        palette.splitter
    };
    let line = Rect::from_center_size(
        response.rect.center(),
        if horizontal {
            vec2(2.0, response.rect.height())
        } else {
            vec2(response.rect.width(), 2.0)
        },
    );
    ui.painter().rect_filled(line, 1.0, color);
}

fn mail_reader_title() -> String {
    format!("winFinder · 메일 읽기 - {}", std::process::id())
}

fn preview_initial_geometry(ctx: &egui::Context) -> (egui::Vec2, Option<egui::Pos2>) {
    let (monitor, decoration) = ctx.input(|input| {
        let viewport = input.viewport();
        let decoration = match (viewport.outer_rect, viewport.inner_rect) {
            (Some(outer), Some(inner)) => vec2(
                (outer.width() - inner.width()).clamp(0.0, 80.0),
                (outer.height() - inner.height()).clamp(0.0, 100.0),
            ),
            _ => vec2(16.0, 40.0),
        };
        (viewport.monitor_size, decoration)
    });
    let scale = ctx.pixels_per_point().max(0.1);
    if let Some([left, top, right, bottom]) = winfinder_shell::monitor_work_area()
        && right > left
        && bottom > top
    {
        let work = vec2((right - left) as f32 / scale, (bottom - top) as f32 / scale);
        let outer_height = work.y.min(work.x * 4.0 / 3.0);
        let outer_width = outer_height * 3.0 / 4.0;
        let inner = vec2(
            (outer_width - decoration.x).max(1.0),
            (outer_height - decoration.y).max(1.0),
        );
        let position = pos2(
            left as f32 / scale + (work.x - outer_width) / 2.0,
            top as f32 / scale + (work.y - outer_height) / 2.0,
        );
        return (inner, Some(position));
    }
    let available = monitor.unwrap_or(vec2(800.0, 800.0));
    let outer_height = (available.y - 48.0).max(1.0).min(available.x * 4.0 / 3.0);
    (
        vec2(
            (outer_height * 3.0 / 4.0 - decoration.x).max(1.0),
            (outer_height - decoration.y).max(1.0),
        ),
        None,
    )
}

fn folder_tab_button(
    ui: &mut Ui,
    label: impl Into<egui::WidgetText>,
    selected: bool,
    can_close: bool,
    hover_since: &mut Option<f64>,
) -> (Response, Option<Response>) {
    let close_slot = egui::IdSalt::new("close-slot");
    let tab = egui::Button::selectable(
        selected,
        (
            label.into(),
            egui::Atom::custom(close_slot, vec2(16.0, 16.0)),
        ),
    )
    .sense(Sense::click_and_drag())
    .atom_ui(ui);
    let show_close = if ui.input(|input| input.pointer.has_pointer())
        && ui.rect_contains_pointer(tab.response.rect)
        && !tab.response.dragged()
        && egui::DragAndDrop::payload::<TabDrag>(ui.ctx()).is_none()
    {
        let now = ui.input(|input| input.time);
        let remaining = *hover_since.get_or_insert(now) + TAB_CLOSE_DELAY.as_secs_f64() - now;
        if remaining > 0.0 {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(remaining));
            false
        } else {
            true
        }
    } else {
        *hover_since = None;
        false
    };
    let close = tab.rect(close_slot).map(|rect| {
        let sense = if show_close && can_close {
            Sense::CLICK | Sense::DRAG
        } else {
            Sense::HOVER
        };
        let response = ui.interact(rect, tab.response.id.with("close-tab"), sense);
        if show_close {
            let hint = if can_close {
                "탭 닫기"
            } else {
                "마지막 탭은 닫을 수 없습니다"
            };
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, can_close, hint));
            let visuals = ui.style().interact(&response);
            if can_close && (response.hovered() || response.is_pointer_button_down_on()) {
                ui.painter().rect_filled(rect, 3.0, visuals.bg_fill);
            }
            let color = if can_close {
                visuals.fg_stroke.color
            } else {
                ui.visuals().weak_text_color()
            };
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "×",
                FontId::proportional(14.0),
                color,
            );
            response.on_hover_text(hint)
        } else {
            response
        }
    });
    (tab.response, close)
}

fn pane_contents(
    ui: &mut Ui,
    pane: &mut Pane,
    pane_index: usize,
    drop_hover: Option<&DropSite>,
    thumbnails: &mut ThumbnailStore,
    cut_paths: &HashSet<&Path>,
    archive_parent: Option<&Path>,
) -> Vec<Action> {
    let mut actions = Vec::new();

    ui.horizontal_top(|ui| {
        let mut switch = None;
        let mut close = None;
        let mut moved = None;
        let can_close = pane.tabs.len() > 1;
        let add_width = 30.0 + ui.spacing().item_spacing.x;
        let scroll_id = ui.make_persistent_id(("tab-scroll", pane_index));
        let active_id = pane.active_tab().id;
        let previous_active = ui.ctx().data_mut(|data| {
            let previous = data.get_temp::<u64>(scroll_id);
            data.insert_temp(scroll_id, active_id);
            previous
        });
        let default_scroll_style = ui.spacing().scroll;
        let scroll_width = (ui.available_width() - add_width).max(0.0);
        let bar_height = default_scroll_style.bar_width + default_scroll_style.bar_inner_margin;
        let top = ui.cursor().min;
        let hover_rect = Rect::from_min_size(
            top,
            vec2(
                scroll_width,
                pane.tab_scroll.content_size.y
                    + if pane.tab_scroll.scrollbar.is_some() {
                        bar_height
                    } else {
                        0.0
                    },
            ),
        );
        let holding_bar = ui.input(|input| {
            input.pointer.primary_down()
                && input.pointer.press_origin().is_some_and(|pos| {
                    pane.tab_scroll
                        .scrollbar
                        .is_some_and(|rect| rect.contains(pos))
                })
        });
        let was_overflowing = pane.tab_scroll.content_size.x > scroll_width + 0.5;
        let hovering =
            ui.input(|input| input.pointer.has_pointer()) && ui.rect_contains_pointer(hover_rect);
        let show_bar = if was_overflowing && (hovering || holding_bar) {
            let now = ui.input(|input| input.time);
            let remaining = *pane.tab_scroll.hover_since.get_or_insert(now)
                + TAB_SCROLLBAR_DELAY.as_secs_f64()
                - now;
            if remaining > 0.0 {
                ui.ctx()
                    .request_repaint_after(Duration::from_secs_f64(remaining));
            }
            remaining <= 0.0
        } else {
            pane.tab_scroll.hover_since = None;
            false
        };
        // Allocate the full track height as soon as the floating bar becomes visible.
        let scroll_style = &mut ui.spacing_mut().scroll;
        scroll_style.floating = true;
        scroll_style.floating_allocated_width = bar_height;
        scroll_style.bar_outer_margin = 0.0;
        if !show_bar {
            // While egui fades out the old bar, keep its hit area clear of the tabs.
            scroll_style.bar_width = 0.0;
            scroll_style.floating_width = 0.0;
        }
        scroll_style.dormant_background_opacity = 0.12;
        scroll_style.dormant_handle_opacity = 0.30;
        scroll_style.active_background_opacity = 0.12;
        scroll_style.interact_background_opacity = 0.15;
        scroll_style.active_handle_opacity = 0.30;
        scroll_style.interact_handle_opacity = 0.40;
        let output = egui::ScrollArea::horizontal()
            .id_salt(scroll_id)
            .auto_shrink([false, true])
            .scroll_source(
                egui::scroll_area::ScrollSource::SCROLL_BAR
                    | egui::scroll_area::ScrollSource::MOUSE_WHEEL,
            )
            .max_width(scroll_width)
            .min_scrolled_width(0.0)
            .scroll_bar_visibility(if show_bar {
                egui::scroll_area::ScrollBarVisibility::AlwaysVisible
            } else {
                egui::scroll_area::ScrollBarVisibility::AlwaysHidden
            })
            .show(ui, |ui| {
                let clip = ui.clip_rect();
                let mut tab_rects = Vec::with_capacity(pane.tabs.len());
                ui.horizontal(|ui| {
                    for (index, tab) in pane.tabs.iter_mut().enumerate() {
                        let (response, close_button) = ui
                            .push_id(("tab", pane_index, tab.id), |ui| {
                                folder_tab_button(
                                    ui,
                                    tab.display_name(),
                                    index == pane.active,
                                    can_close,
                                    &mut tab.close_hover_since,
                                )
                            })
                            .inner;
                        tab_rects.push(response.rect);
                        if response.drag_started_by(egui::PointerButton::Primary) {
                            egui::DragAndDrop::set_payload(
                                ui.ctx(),
                                TabDrag {
                                    pane_index,
                                    id: tab.id,
                                },
                            );
                        }
                        if close_button.is_some_and(|button| button.clicked()) {
                            close = Some(index);
                        } else if response.clicked() {
                            switch = Some(index);
                        }
                        if index == pane.active && previous_active != Some(active_id) {
                            response.scroll_to_me(Some(Align::Center));
                        }
                        response.context_menu(|ui| {
                            if ui
                                .add_enabled(can_close, egui::Button::new("탭 닫기"))
                                .clicked()
                            {
                                close = Some(index);
                                ui.close();
                            }
                        });
                    }
                });
                if let Some(drag) = egui::DragAndDrop::payload::<TabDrag>(ui.ctx())
                    && drag.pane_index == pane_index
                    && let Some(pointer) = ui.input(|input| input.pointer.interact_pos())
                    && let (Some(first), Some(last)) = (tab_rects.first(), tab_rects.last())
                    && clip.contains(pointer)
                    && (first.top()..=first.bottom()).contains(&pointer.y)
                {
                    let slot = tab_rects.partition_point(|rect| rect.center().x < pointer.x);
                    let x = tab_rects.get(slot).map_or(last.right(), Rect::left);
                    let x = x.clamp(
                        clip.left() + 1.0,
                        (clip.right() - 1.0).max(clip.left() + 1.0),
                    );
                    ui.painter().vline(
                        x,
                        first.y_range(),
                        Stroke::new(2.0, ui.visuals().selection.stroke.color),
                    );
                    if ui.input(|input| input.pointer.button_released(egui::PointerButton::Primary))
                    {
                        egui::DragAndDrop::clear_payload(ui.ctx());
                        moved = Some(Action::MoveTab {
                            id: drag.id,
                            insert_at: slot,
                        });
                    } else {
                        let edge = 24.0_f32.min(clip.width() / 3.0);
                        let left = clip.left() + edge;
                        let right = clip.right() - edge;
                        let delta = (left - pointer.x).max(0.0) - (pointer.x - right).max(0.0);
                        if delta != 0.0 {
                            ui.scroll_with_delta_animation(
                                vec2(delta * 0.4, 0.0),
                                egui::style::ScrollAnimation::none(),
                            );
                            ui.ctx().request_repaint_after(Duration::from_millis(16));
                        }
                    }
                }
            });
        let overflows = output.content_size.x > scroll_width + 0.5;
        let tabs_rect = Rect::from_min_size(
            output.inner_rect.min,
            vec2(output.inner_rect.width(), output.content_size.y),
        );
        if was_overflowing != overflows && (show_bar || ui.rect_contains_pointer(tabs_rect)) {
            ui.ctx().request_repaint();
        }
        pane.tab_scroll.content_size = output.content_size;
        pane.tab_scroll.scrollbar = show_bar
            .then(|| Rect::from_min_size(tabs_rect.left_bottom(), vec2(scroll_width, bar_height)));
        ui.spacing_mut().scroll = default_scroll_style;
        if ui
            .small_button("+")
            .on_hover_text(format!(
                "새 탭 (최대 {}개)",
                winfinder_core::MAX_TABS_PER_PANE
            ))
            .clicked()
        {
            actions.push(Action::NewTab);
        }
        if let Some(index) = switch {
            actions.push(Action::SwitchTab(index));
        }
        if let Some(index) = close {
            actions.push(Action::CloseTab(index));
        }
        actions.extend(moved);
    });

    let current_path = pane
        .active_tab()
        .history
        .current()
        .cloned()
        .unwrap_or_default();
    let active_index = pane.active;
    let tab = pane.active_tab_mut();
    if ui.input(|input| input.pointer.primary_pressed()) {
        tab.hold_renamed = false;
    }
    let palette = Palette::from_visuals(ui.visuals());

    if tab.address_editing {
        let available = ui.available_width();
        let response = ui.add_sized(
            [available, ui.spacing().interact_size.y],
            egui::TextEdit::singleline(&mut tab.address_buffer)
                .font(egui::FontId::proportional(11.0))
                .hint_text("경로 입력"),
        );
        if tab.address_focus {
            response.request_focus();
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), response.id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::select_all_str(
                        &tab.address_buffer,
                    )));
                state.store(ui.ctx(), response.id);
            }
            tab.address_focus = false;
        }
        let clicked_elsewhere = ui.input(|input| input.pointer.any_click())
            && ui
                .ctx()
                .pointer_latest_pos()
                .is_some_and(|pos| !response.rect.contains(pos));
        if ui.input(|input| input.key_pressed(Key::Enter)) {
            let path = PathBuf::from(tab.address_buffer.trim());
            if !path.as_os_str().is_empty() {
                actions.push(Action::Navigate(path));
            }
            tab.address_editing = false;
        } else if ui.input(|input| input.key_pressed(Key::Escape)) || clicked_elsewhere {
            tab.address_editing = false;
        } else if !response.has_focus() {
            response.request_focus();
        }
    } else {
        let action_count = actions.len();
        let address_frame = egui::Frame::new()
            .fill(palette.path_bg)
            .stroke(Stroke::new(1.0, palette.pane_border))
            .corner_radius(4.0)
            .inner_margin(egui::Margin::symmetric(6, 2))
            .show(ui, |ui| {
                let size = vec2(ui.available_width(), ui.spacing().interact_size.y);
                ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .small_button("⌨")
                        .on_hover_text("경로 직접 입력 (Ctrl+L)")
                        .clicked()
                    {
                        actions.push(Action::StartAddressEdit);
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Label::new(
                                    RichText::new(breadcrumb_label(&current_path))
                                        .size(11.0)
                                        .color(palette.text),
                                )
                                .truncate()
                                .sense(Sense::click()),
                            )
                            .on_hover_text(current_path.display().to_string())
                            .clicked()
                        {
                            actions.push(Action::StartAddressEdit);
                        }
                    });
                });
            });
        if address_frame.response.interact(Sense::click()).clicked()
            && actions.len() == action_count
        {
            actions.push(Action::StartAddressEdit);
        }
    }

    if let Some(error) = &tab.error {
        ui.add(egui::Label::new(RichText::new(error).color(palette.danger)).truncate())
            .on_hover_text(error);
    }

    if matches!(tab.view_mode, ViewMode::Details | ViewMode::List) {
        let (sort_key, resized) =
            draw_header(ui, &palette, &mut tab.columns, tab.sort, tab.sort_desc);
        if let Some(key) = sort_key {
            actions.push(Action::SetSort(key));
        }
        if resized {
            actions.push(Action::ColumnsChanged);
        }
    }

    let files_rect = ui.available_rect_before_wrap().intersect(ui.clip_rect());
    tab.content_rect = files_rect;
    if drop_hover.is_some_and(|hover| hover.pane == pane_index && hover.path == current_path) {
        ui.painter().rect_stroke(
            files_rect,
            2.0,
            Stroke::new(1.0, palette.accent),
            StrokeKind::Inside,
        );
    }
    let background = ui.interact(
        files_rect,
        ui.make_persistent_id(("files-background", pane_index, active_index)),
        Sense::click(),
    );

    tab.row_pitch = ROW_HEIGHT + ui.spacing().item_spacing.y;
    let mut hit_rows = Vec::new();
    let mut action = None;
    let view_len = tab.view.len();
    let view_mode = tab.view_mode;
    let parent_path = parent_folder(&current_path, archive_parent);
    let parent_rows = usize::from(parent_path.is_some());
    let reveal_index = if !std::mem::take(&mut tab.reveal_selection) {
        None
    } else if tab.parent_selected && parent_path.is_some() {
        Some(0)
    } else {
        tab.focus_index().map(|index| index + parent_rows)
    };
    let parent_visual_state = ItemVisualState {
        selected: tab.parent_selected,
        ..Default::default()
    };

    if view_mode == ViewMode::Icons || view_mode == ViewMode::Tiles {
        let tile = view_mode == ViewMode::Tiles;
        let output = egui::ScrollArea::vertical()
            .id_salt(("files-grid", pane_index, active_index))
            .auto_shrink([false, false])
            .vertical_scroll_offset(tab.scroll)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if view_len == 0 && parent_path.is_none() {
                    ui.label(RichText::new("빈 폴더").color(palette.text_weak));
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    if let Some(parent) = parent_path {
                        let entry = parent_entry(parent);
                        let response = draw_grid_cell(
                            ui,
                            &entry,
                            &palette,
                            tab.show_extensions,
                            parent_visual_state,
                            tile,
                            thumbnails,
                        );
                        if response.interact_rect.is_positive() {
                            hit_rows.push((response.interact_rect, parent.to_path_buf(), true));
                        }
                        if response.double_clicked() {
                            action = Some(Action::Navigate(parent.to_path_buf()));
                        }
                        if reveal_index == Some(0) {
                            response
                                .scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
                        }
                    }
                    for row in 0..view_len {
                        let entry = tab.entries[tab.view[row]].clone();
                        let path = entry.path.clone();
                        let is_dir = entry.is_dir;
                        let hovered = drop_hover
                            .is_some_and(|hover| hover.pane == pane_index && hover.path == path);
                        let response = draw_grid_cell(
                            ui,
                            &entry,
                            &palette,
                            tab.show_extensions,
                            ItemVisualState {
                                selected: tab.selection.contains(&path),
                                drop_hover: hovered,
                                cut: cut_paths.contains(path.as_path()),
                            },
                            tile,
                            thumbnails,
                        );
                        if reveal_index == Some(row + parent_rows) {
                            response
                                .scroll_to_me_animation(None, egui::style::ScrollAnimation::none());
                        }
                        if response.interact_rect.is_positive() {
                            hit_rows.push((response.interact_rect, path.clone(), is_dir));
                        }
                        if let Some(item_action) =
                            file_item_action(&response, tab, path, &mut actions)
                        {
                            action = Some(item_action);
                        }
                    }
                });
                ui.add_space(if tile { TILE_CELL.y } else { ICON_CELL.y });
            });
        tab.scroll = output.state.clamped_offset().y;
    } else {
        let item_rows = view_len + parent_rows;
        if let Some(index) = reveal_index {
            tab.scroll = scroll_to_show_row(
                index,
                tab.scroll,
                files_rect.height(),
                tab.row_pitch,
            );
        }
        let output = egui::ScrollArea::vertical()
            .id_salt(("files", pane_index, active_index))
            .auto_shrink([false, false])
            .vertical_scroll_offset(tab.scroll)
            .show_rows(
                ui,
                ROW_HEIGHT,
                item_rows + 1, // Reserve a blank row for the folder background menu.
                |ui, range| {
                    if range.start == 0
                        && let Some(parent) = parent_path
                    {
                        let response = draw_row(
                            ui,
                            &parent_entry(parent),
                            &palette,
                            &tab.columns,
                            tab.show_extensions,
                            parent_visual_state,
                        );
                        if response.interact_rect.is_positive() {
                            hit_rows.push((response.interact_rect, parent.to_path_buf(), true));
                        }
                        if response.double_clicked() {
                            action = Some(Action::Navigate(parent.to_path_buf()));
                        }
                    }
                    for row in range.start.max(parent_rows)..range.end.min(item_rows) {
                        let entry_index = row - parent_rows;
                        let entry = tab.entries[tab.view[entry_index]].clone();
                        let path = entry.path.clone();
                        let is_dir = entry.is_dir;
                        let hovered = drop_hover
                            .is_some_and(|hover| hover.pane == pane_index && hover.path == path);
                        let response = draw_row(
                            ui,
                            &entry,
                            &palette,
                            &tab.columns,
                            tab.show_extensions,
                            ItemVisualState {
                                selected: tab.selection.contains(&path),
                                drop_hover: hovered,
                                cut: cut_paths.contains(path.as_path()),
                            },
                        );
                        if response.interact_rect.is_positive() {
                            hit_rows.push((response.interact_rect, path.clone(), is_dir));
                        }
                        if let Some(item_action) =
                            file_item_action(&response, tab, path, &mut actions)
                        {
                            action = Some(item_action);
                        }
                    }
                },
            );
        tab.scroll = output.state.clamped_offset().y;
    }

    tab.hit_rows = hit_rows;
    if background.secondary_clicked() && action.is_none() {
        let over_item = ui
            .ctx()
            .pointer_latest_pos()
            .is_some_and(|pos| tab.hit_rows.iter().any(|(rect, _, _)| rect.contains(pos)));
        if !over_item {
            action = Some(Action::ShellMenu {
                paths: Vec::new(),
                background: Some(current_path.clone()),
            });
        }
    }
    if let Some(action) = action {
        actions.push(action);
    }

    actions
}

fn file_item_action(
    response: &Response,
    tab: &mut Tab,
    path: PathBuf,
    actions: &mut Vec<Action>,
) -> Option<Action> {
    let selected = tab.selection.contains(&path);
    if response.secondary_clicked() {
        let paths = if selected {
            tab.selection.paths()
        } else {
            actions.push(Action::Select(path.clone()));
            vec![path]
        };
        return Some(Action::ShellMenu {
            paths,
            background: None,
        });
    }
    if tab.hold_renamed {
        return None;
    }
    if rename_hold_elapsed(response) {
        tab.hold_renamed = true;
        if !selected {
            actions.push(Action::Select(path.clone()));
        }
        return Some(Action::Rename(path));
    }
    if response.drag_started_by(egui::PointerButton::Primary) {
        let paths = if selected {
            tab.selection.paths()
        } else {
            vec![path]
        };
        return Some(Action::StartDrag(paths));
    }
    if response.double_clicked() {
        return Some(Action::Open(path));
    }
    if response.clicked() {
        let modifiers = response.ctx.input(|input| input.modifiers);
        return Some(if modifiers.shift {
            Action::SelectRange(path, modifiers.command)
        } else if modifiers.command {
            Action::ToggleSelect(path)
        } else {
            Action::Select(path)
        });
    }
    None
}

fn rename_hold_elapsed(response: &Response) -> bool {
    if !response.is_pointer_button_down_on() || !response.contains_pointer() {
        return false;
    }
    let max_distance = response
        .ctx
        .options(|options| options.input_options.max_click_dist);
    let remaining = response.ctx.input(|input| {
        let pointer = &input.pointer;
        let start = pointer.press_start_time()?;
        let origin = pointer.press_origin()?;
        let position = pointer.latest_pos()?;
        (input.focused
            && pointer.primary_down()
            && !pointer.secondary_down()
            && !input.modifiers.any()
            && response.interact_rect.contains(origin)
            && origin.distance(position) <= max_distance)
            .then_some(start + RENAME_HOLD.as_secs_f64() - input.time)
    });
    match remaining {
        Some(remaining) if remaining <= 0.0 => true,
        Some(remaining) => {
            response
                .ctx
                .request_repaint_after(Duration::from_secs_f64(remaining));
            false
        }
        None => false,
    }
}

#[allow(clippy::too_many_arguments, dead_code)]
fn background_menu(
    ui: &mut Ui,
    actions: &mut Vec<Action>,
    current_path: &Path,
    clipboard_available: bool,
    view_mode: ViewMode,
    sort: SortKey,
    sort_desc: bool,
    show_hidden: bool,
    show_extensions: bool,
) {
    ui.set_min_width(220.0);
    if ui
        .add_enabled(clipboard_available, egui::Button::new("붙여넣기"))
        .clicked()
    {
        actions.push(Action::Paste(current_path.to_path_buf()));
        ui.close();
    }
    if ui.button("새 폴더").clicked() {
        actions.push(Action::NewFolder(current_path.to_path_buf()));
        ui.close();
    }
    if ui.button("새로 고침").clicked() {
        actions.push(Action::Refresh);
        ui.close();
    }
    ui.separator();
    ui.menu_button(format!("보기: {}", view_mode.label()), |ui| {
        for mode in ViewMode::all() {
            if ui
                .selectable_label(view_mode == mode, mode.label())
                .clicked()
            {
                actions.push(Action::SetView(mode));
                ui.close();
            }
        }
    });
    sort_menu(ui, actions, sort, sort_desc);
    ui.separator();
    let mut hidden = show_hidden;
    if ui.checkbox(&mut hidden, "숨김 항목 표시").changed() {
        actions.push(Action::SetHidden(hidden));
    }
    let mut extensions = show_extensions;
    if ui.checkbox(&mut extensions, "파일 확장명 표시").changed() {
        actions.push(Action::SetShowExtensions(extensions));
    }
    ui.separator();
    if ui.button("경로 복사").clicked() {
        actions.push(Action::CopyPath(vec![current_path.to_path_buf()]));
        ui.close();
    }
    if ui.button("속성").clicked() {
        actions.push(Action::Properties(vec![current_path.to_path_buf()]));
        ui.close();
    }
    ui.separator();
    if ui.button("추가 옵션...").clicked() {
        actions.push(Action::ShellMenu {
            paths: Vec::new(),
            background: Some(current_path.to_path_buf()),
        });
        ui.close();
    }
}

#[allow(clippy::too_many_arguments, dead_code)]
fn item_menu(
    ui: &mut Ui,
    actions: &mut Vec<Action>,
    path: &Path,
    is_dir: bool,
    selection: Vec<PathBuf>,
    view_mode: ViewMode,
    sort: SortKey,
    sort_desc: bool,
    show_hidden: bool,
    show_extensions: bool,
) {
    ui.set_min_width(230.0);
    if selection.len() > 1 {
        ui.label(RichText::new(format!("{}개 항목", selection.len())).weak());
        ui.separator();
    }
    if ui.button("열기").clicked() {
        actions.push(Action::Open(path.to_path_buf()));
        ui.close();
    }
    if is_dir {
        if ui.button("새 탭에서 열기").clicked() {
            actions.push(Action::OpenInNewTab(path.to_path_buf()));
            ui.close();
        }
        if ui.button("새 창에서 열기").clicked() {
            actions.push(Action::OpenInNewWindow(path.to_path_buf()));
            ui.close();
        }
        if ui.button("반대 패널에서 열기").clicked() {
            actions.push(Action::OpenInOtherPane(path.to_path_buf()));
            ui.close();
        }
    } else if ui.button("연결 프로그램...").clicked() {
        actions.push(Action::OpenWith(path.to_path_buf()));
        ui.close();
    }
    if !is_dir && ui.button("미리보기").clicked() {
        actions.push(Action::Preview(path.to_path_buf()));
        ui.close();
    }
    ui.separator();
    if ui.button("잘라내기").clicked() {
        actions.push(Action::Cut);
        ui.close();
    }
    if ui.button("복사").clicked() {
        actions.push(Action::Copy);
        ui.close();
    }
    ui.separator();
    if ui.button("이름 변경").clicked() {
        actions.push(Action::Rename(path.to_path_buf()));
        ui.close();
    }
    if ui.button("삭제").clicked() {
        actions.push(Action::Delete(selection.clone(), false));
        ui.close();
    }
    if ui.button("영구 삭제").clicked() {
        actions.push(Action::Delete(selection.clone(), true));
        ui.close();
    }
    ui.separator();
    if ui.button("경로 복사").clicked() {
        actions.push(Action::CopyPath(selection.clone()));
        ui.close();
    }
    if ui.button("속성").clicked() {
        actions.push(Action::Properties(selection.clone()));
        ui.close();
    }
    ui.separator();
    ui.menu_button(format!("보기: {}", view_mode.label()), |ui| {
        for mode in ViewMode::all() {
            if ui
                .selectable_label(view_mode == mode, mode.label())
                .clicked()
            {
                actions.push(Action::SetView(mode));
                ui.close();
            }
        }
    });
    sort_menu(ui, actions, sort, sort_desc);
    let mut hidden = show_hidden;
    if ui.checkbox(&mut hidden, "숨김 항목 표시").changed() {
        actions.push(Action::SetHidden(hidden));
    }
    let mut extensions = show_extensions;
    if ui.checkbox(&mut extensions, "파일 확장명 표시").changed() {
        actions.push(Action::SetShowExtensions(extensions));
    }
    ui.separator();
    if ui.button("추가 옵션...").clicked() {
        actions.push(Action::ShellMenu {
            paths: selection,
            background: None,
        });
        ui.close();
    }
}

fn sort_menu(ui: &mut Ui, actions: &mut Vec<Action>, sort: SortKey, sort_desc: bool) {
    ui.menu_button(format!("정렬: {}", sort_label(sort)), |ui| {
        for (key, label) in [
            (SortKey::Name, "이름"),
            (SortKey::Size, "크기"),
            (SortKey::Modified, "수정일"),
            (SortKey::Created, "만든 날짜"),
            (SortKey::Accessed, "액세스한 날짜"),
            (SortKey::Type, "유형"),
        ] {
            if ui.selectable_label(sort == key, label).clicked() {
                actions.push(Action::SetSort(key));
                ui.close();
            }
        }
        ui.separator();
        let mut desc = sort_desc;
        if ui.checkbox(&mut desc, "내림차순").changed() {
            actions.push(Action::SetSortDesc(desc));
        }
    });
}

#[derive(Clone, Copy)]
enum Icon {
    NewFolder,
    Rename,
    Delete,
    Preview,
    LayoutOne,
    LayoutTwo,
    LayoutFour,
    Sun,
    Moon,
}

fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, selected: bool) -> Response {
    let size = vec2(28.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let visuals = ui.style().interact(&response);
    let fill = if selected {
        ui.visuals().selection.bg_fill
    } else {
        visuals.bg_fill
    };
    let stroke = if selected {
        ui.visuals().selection.stroke
    } else {
        visuals.bg_stroke
    };
    let color = if selected {
        ui.visuals().selection.stroke.color
    } else {
        visuals.fg_stroke.color
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 4.0, fill);
    painter.rect_stroke(rect, 4.0, stroke, StrokeKind::Inside);
    draw_icon(painter, icon, rect.shrink(6.0), color, fill);
    response.on_hover_text(tooltip)
}

fn draw_icon(painter: &Painter, icon: Icon, rect: Rect, color: Color32, bg: Color32) {
    let stroke = Stroke::new(1.5, color);
    let center = rect.center();
    match icon {
        Icon::NewFolder => {
            let tab = Rect::from_min_max(
                pos2(rect.left() + 1.0, rect.top() + 1.0),
                pos2(rect.left() + rect.width() * 0.58, rect.top() + 5.0),
            );
            painter.rect_filled(tab, 1.0, color);
            let body = Rect::from_min_max(
                pos2(rect.left() + 1.0, rect.top() + 4.0),
                pos2(rect.right() - 1.0, rect.bottom() - 1.0),
            );
            painter.rect_stroke(body, 2.0, stroke, StrokeKind::Inside);
            let plus = pos2(rect.right() - 3.0, rect.bottom() - 3.0);
            painter.line_segment([plus - vec2(3.5, 0.0), plus + vec2(3.5, 0.0)], stroke);
            painter.line_segment([plus - vec2(0.0, 3.5), plus + vec2(0.0, 3.5)], stroke);
        }
        Icon::Rename => {
            let tip = pos2(rect.left() + 1.5, rect.bottom() - 1.5);
            let end = pos2(rect.right() - 2.0, rect.top() + 2.0);
            painter.line_segment([tip, end], Stroke::new(2.4, color));
            painter.add(egui::Shape::convex_polygon(
                vec![tip, tip + vec2(4.0, -1.0), tip + vec2(1.0, -4.0)],
                color,
                Stroke::NONE,
            ));
            painter.line_segment(
                [end + vec2(-2.5, 2.5), end + vec2(0.5, -0.5)],
                Stroke::new(1.5, color),
            );
        }
        Icon::Delete => {
            painter.line_segment(
                [
                    pos2(rect.left() + 2.0, rect.top() + 4.0),
                    pos2(rect.right() - 2.0, rect.top() + 4.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(rect.left() + 5.0, rect.top() + 4.0),
                    pos2(rect.left() + 6.0, rect.top() + 1.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(rect.left() + 6.0, rect.top() + 1.0),
                    pos2(rect.right() - 6.0, rect.top() + 1.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(rect.right() - 6.0, rect.top() + 1.0),
                    pos2(rect.right() - 5.0, rect.top() + 4.0),
                ],
                stroke,
            );
            let body = Rect::from_min_max(
                pos2(rect.left() + 3.5, rect.top() + 5.5),
                pos2(rect.right() - 3.5, rect.bottom() - 1.0),
            );
            painter.rect_stroke(body, 1.0, stroke, StrokeKind::Inside);
            painter.line_segment(
                [
                    pos2(body.left() + 3.0, body.top() + 2.0),
                    pos2(body.left() + 3.0, body.bottom() - 2.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(body.right() - 3.0, body.top() + 2.0),
                    pos2(body.right() - 3.0, body.bottom() - 2.0),
                ],
                stroke,
            );
        }
        Icon::Preview => {
            let left = pos2(rect.left() + 0.5, center.y);
            let right = pos2(rect.right() - 0.5, center.y);
            let top = pos2(center.x, rect.top() + 2.0);
            let bottom = pos2(center.x, rect.bottom() - 2.0);
            let mut points = Vec::new();
            for step in 0..=12 {
                points.push(quadratic_bezier(left, top, right, step as f32 / 12.0));
            }
            for step in 0..=12 {
                points.push(quadratic_bezier(right, bottom, left, step as f32 / 12.0));
            }
            painter.add(egui::Shape::line(points, stroke));
            painter.circle_filled(center, rect.width() * 0.13, color);
        }
        Icon::LayoutOne => {
            painter.rect_stroke(rect.shrink(1.0), 2.0, stroke, StrokeKind::Inside);
        }
        Icon::LayoutTwo => {
            let outer = rect.shrink(1.0);
            painter.rect_stroke(outer, 2.0, stroke, StrokeKind::Inside);
            painter.line_segment(
                [pos2(center.x, outer.top()), pos2(center.x, outer.bottom())],
                stroke,
            );
        }
        Icon::LayoutFour => {
            let outer = rect.shrink(1.0);
            painter.rect_stroke(outer, 2.0, stroke, StrokeKind::Inside);
            painter.line_segment(
                [pos2(center.x, outer.top()), pos2(center.x, outer.bottom())],
                stroke,
            );
            painter.line_segment(
                [pos2(outer.left(), center.y), pos2(outer.right(), center.y)],
                stroke,
            );
        }
        Icon::Sun => {
            painter.circle_stroke(center, 3.3, stroke);
            for step in 0..8 {
                let angle = step as f32 * std::f32::consts::TAU / 8.0;
                let direction = vec2(angle.cos(), angle.sin());
                painter.line_segment(
                    [center + direction * 5.2, center + direction * 7.0],
                    Stroke::new(1.3, color),
                );
            }
        }
        Icon::Moon => {
            painter.circle_filled(center + vec2(-0.5, 0.0), 5.2, color);
            painter.circle_filled(center + vec2(2.0, -1.6), 4.7, bg);
        }
    }
}

fn quadratic_bezier(start: egui::Pos2, control: egui::Pos2, end: egui::Pos2, t: f32) -> egui::Pos2 {
    let one_minus = 1.0 - t;
    egui::Pos2::new(
        one_minus * one_minus * start.x + 2.0 * one_minus * t * control.x + t * t * end.x,
        one_minus * one_minus * start.y + 2.0 * one_minus * t * control.y + t * t * end.y,
    )
}

struct Palette {
    pane_active: Color32,
    pane_inactive: Color32,
    pane_border: Color32,
    accent: Color32,
    path_bg: Color32,
    header_bg: Color32,
    header_text: Color32,
    row_selected: Color32,
    row_hover: Color32,
    text: Color32,
    text_weak: Color32,
    text_hidden: Color32,
    badge_text: Color32,
    danger: Color32,
    splitter: Color32,
    splitter_hover: Color32,
}

impl Palette {
    fn from_visuals(visuals: &egui::Visuals) -> Self {
        if visuals.dark_mode {
            Self {
                pane_active: Color32::from_rgb(29, 31, 35),
                pane_inactive: Color32::from_rgb(23, 24, 27),
                pane_border: Color32::from_rgb(49, 51, 56),
                accent: Color32::from_rgb(80, 140, 230),
                path_bg: Color32::from_rgb(34, 36, 41),
                header_bg: Color32::from_rgb(34, 36, 41),
                header_text: Color32::from_gray(145),
                row_selected: Color32::from_rgb(43, 72, 111),
                row_hover: Color32::from_rgb(37, 39, 44),
                text: Color32::from_gray(222),
                text_weak: Color32::from_gray(150),
                text_hidden: Color32::from_gray(140),
                badge_text: Color32::from_gray(245),
                danger: Color32::from_rgb(240, 110, 110),
                splitter: Color32::from_gray(43),
                splitter_hover: Color32::from_gray(120),
            }
        } else {
            Self {
                pane_active: Color32::WHITE,
                pane_inactive: Color32::from_rgb(246, 247, 249),
                pane_border: Color32::from_rgb(210, 214, 220),
                accent: Color32::from_rgb(30, 115, 210),
                path_bg: Color32::from_rgb(243, 246, 250),
                header_bg: Color32::from_rgb(237, 241, 246),
                header_text: Color32::from_rgb(95, 100, 110),
                row_selected: Color32::from_rgb(211, 229, 252),
                row_hover: Color32::from_rgb(240, 243, 247),
                text: Color32::from_rgb(28, 31, 36),
                text_weak: Color32::from_rgb(100, 105, 112),
                text_hidden: Color32::from_rgb(145, 150, 158),
                badge_text: Color32::from_rgb(25, 25, 25),
                danger: Color32::from_rgb(190, 40, 40),
                splitter: Color32::from_rgb(208, 212, 218),
                splitter_hover: Color32::from_rgb(130, 136, 146),
            }
        }
    }
}

#[cfg(windows)]
fn run_terminal_command(path: &Path, command: &str) -> Result<std::process::Child, String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("cmd.exe")
        .current_dir(path)
        .arg("/K")
        .raw_arg(command)
        .creation_flags(0x0000_0010)
        .spawn()
        .map_err(|err| format!("CMD 실행 실패: {err}"))
}

#[cfg(not(windows))]
fn run_terminal_command(_path: &Path, _command: &str) -> Result<std::process::Child, String> {
    Err("CMD는 Windows에서만 사용할 수 있습니다".to_string())
}

fn apply_theme(ctx: &egui::Context, theme: Theme) {
    ctx.set_visuals_of(egui::Theme::Light, light_visuals());
    ctx.set_visuals_of(egui::Theme::Dark, dark_visuals());
    ctx.set_theme(match theme {
        Theme::Light => egui::Theme::Light,
        Theme::Dark => egui::Theme::Dark,
    });
}

fn light_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = Color32::from_rgb(247, 248, 250);
    visuals.window_fill = Color32::WHITE;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.faint_bg_color = Color32::from_rgb(241, 243, 247);
    visuals.code_bg_color = Color32::from_rgb(238, 241, 245);
    visuals.selection.bg_fill = Color32::from_rgb(211, 229, 252);
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(0, 70, 140));
    visuals.hyperlink_color = Color32::from_rgb(0, 92, 197);
    visuals.error_fg_color = Color32::from_rgb(190, 40, 40);
    visuals.warn_fg_color = Color32::from_rgb(160, 100, 0);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(242, 244, 248);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(236, 239, 244);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(231, 236, 244);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(224, 231, 241);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(180, 188, 200));
    visuals.widgets.active.bg_fill = Color32::from_rgb(211, 229, 252);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0, 92, 197));
    visuals
}

fn dark_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(22, 23, 26);
    visuals.window_fill = Color32::from_rgb(29, 31, 35);
    visuals.extreme_bg_color = Color32::from_rgb(18, 19, 22);
    visuals.faint_bg_color = Color32::from_additive_luminance(5);
    visuals.code_bg_color = Color32::from_rgb(40, 42, 47);
    visuals.selection.bg_fill = Color32::from_rgb(43, 72, 111);
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(205, 225, 255));
    visuals
}

fn draw_header(
    ui: &mut Ui,
    palette: &Palette,
    columns: &mut ColumnWidths,
    sort: SortKey,
    sort_desc: bool,
) -> (Option<SortKey>, bool) {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, HEADER_HEIGHT), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, palette.header_bg);
    let (name_right, status_right, date_right, type_right) = columns_for(rect, columns);
    let mut resized = false;
    let mut near_handle = false;
    for (index, (left, right)) in [
        (rect.left(), name_right),
        (name_right, status_right),
        (status_right, date_right),
        (date_right, type_right),
    ]
    .into_iter()
    .enumerate()
    {
        let handle = Rect::from_center_size(pos2(right, rect.center().y), vec2(7.0, HEADER_HEIGHT))
            .intersect(rect);
        if !handle.is_positive() {
            continue;
        }
        let handle_response = ui.interact(
            handle,
            ui.make_persistent_id(("column-resize", index)),
            Sense::drag(),
        );
        if handle_response.hovered() || handle_response.dragged() {
            near_handle = true;
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let delta = handle_response.drag_delta().x;
        if delta != 0.0 {
            // Leave space for Size without taking width from the other columns.
            let available_growth = (rect.right() - type_right - 24.0).max(0.0);
            let next_width = (right - left + delta.min(available_growth)).max(0.0);
            let fraction = next_width / column_width_scale(rect).max(1.0);
            match index {
                0 => columns.name = fraction,
                1 => columns.status = next_width,
                2 => columns.modified = fraction,
                3 => columns.kind = fraction,
                _ => unreachable!(),
            }
            *columns = columns.normalized();
            resized = true;
        }
    }

    let font = FontId::proportional(11.0);
    let color = palette.header_text;
    let (name_right, status_right, date_right, type_right) = columns_for(rect, columns);
    let arrow = |key: SortKey| {
        if sort == key {
            if sort_desc { " ▼" } else { " ▲" }
        } else {
            ""
        }
    };
    for (x, right, label) in [
        (
            rect.left() + 8.0,
            name_right,
            format!("Name{}", arrow(SortKey::Name)),
        ),
        (name_right + 4.0, status_right, "Status".to_owned()),
        (
            status_right + 4.0,
            date_right,
            format!("Date Modified{}", arrow(SortKey::Modified)),
        ),
        (
            date_right + 4.0,
            type_right,
            format!("Type{}", arrow(SortKey::Type)),
        ),
        (
            type_right + 4.0,
            rect.right(),
            format!("Size{}", arrow(SortKey::Size)),
        ),
    ] {
        let cell = Rect::from_min_max(pos2(x, rect.top()), pos2(right, rect.bottom()));
        painter.with_clip_rect(cell.intersect(rect)).text(
            pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            label,
            font.clone(),
            color,
        );
    }
    if !near_handle
        && response.clicked()
        && let Some(pos) = response.interact_pointer_pos()
    {
        let key = if pos.x < name_right {
            Some(SortKey::Name)
        } else if pos.x < status_right {
            None
        } else if pos.x < date_right {
            Some(SortKey::Modified)
        } else if pos.x < type_right {
            Some(SortKey::Type)
        } else {
            Some(SortKey::Size)
        };
        return (key, resized);
    }
    (None, resized)
}

fn draw_row(
    ui: &mut Ui,
    entry: &Entry,
    palette: &Palette,
    columns: &ColumnWidths,
    show_extensions: bool,
    state: ItemVisualState,
) -> egui::Response {
    let width = ui.available_width();
    let (_, rect) = ui.allocate_space(vec2(width, ROW_HEIGHT));
    let response = ui.interact(
        rect,
        ui.make_persistent_id(&entry.path),
        Sense::click_and_drag(),
    );
    let painter = state.paint_background(ui, &response, palette, 0.0);
    let painter = &painter;

    let badge = Rect::from_min_size(
        pos2(rect.left() + 5.0, rect.center().y - 8.0),
        vec2(16.0, 16.0),
    );
    draw_badge(painter, entry, badge, palette, 8.0);

    let (name_right, status_right, date_right, type_right) = columns_for(rect, columns);
    let text_color = if entry.hidden {
        palette.text_hidden
    } else {
        palette.text
    };
    let name_rect = Rect::from_min_max(
        pos2(rect.left() + 26.0, rect.top()),
        pos2(name_right, rect.bottom()),
    );
    painter.with_clip_rect(name_rect.intersect(rect)).text(
        pos2(rect.left() + 26.0, rect.center().y),
        Align2::LEFT_CENTER,
        entry.display_name(show_extensions),
        FontId::proportional(12.5),
        text_color,
    );
    draw_cloud_status(painter, entry, pos2(name_right + 12.0, rect.center().y), status_right - name_right - 8.0);

    let secondary = palette.text_weak;
    painter.with_clip_rect(rect).text(
        pos2(type_right + 4.0, rect.center().y),
        Align2::LEFT_CENTER,
        if entry.is_dir {
            String::new()
        } else {
            format_size(entry.size)
        },
        FontId::proportional(11.0),
        secondary,
    );
    painter
        .with_clip_rect(
            Rect::from_min_max(
                pos2(status_right, rect.top()),
                pos2(date_right, rect.bottom()),
            )
            .intersect(rect),
        )
        .text(
            pos2(status_right + 4.0, rect.center().y),
            Align2::LEFT_CENTER,
            format_time(entry.modified),
            FontId::proportional(11.0),
            secondary,
        );
    painter
        .with_clip_rect(
            Rect::from_min_max(
                pos2(date_right + 4.0, rect.top()),
                pos2(type_right, rect.bottom()),
            )
            .intersect(rect),
        )
        .text(
            pos2(date_right + 4.0, rect.center().y),
            Align2::LEFT_CENTER,
            entry.type_label(),
            FontId::proportional(11.0),
            secondary,
        );

    response
}

#[derive(Clone, Copy, Default)]
struct ItemVisualState {
    selected: bool,
    drop_hover: bool,
    cut: bool,
}

impl ItemVisualState {
    fn paint_background(
        self,
        ui: &Ui,
        response: &Response,
        palette: &Palette,
        radius: f32,
    ) -> Painter {
        let mut painter = ui.painter().clone();
        let fill = if self.drop_hover {
            palette.accent.gamma_multiply(0.32)
        } else if self.selected {
            palette
                .row_selected
                .gamma_multiply(if self.cut { 0.6 } else { 1.0 })
        } else if response.hovered() {
            palette.row_hover
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            painter.rect_filled(response.rect, radius, fill);
        }
        if self.drop_hover {
            painter.rect_stroke(
                response.rect,
                radius,
                Stroke::new(1.0, palette.accent),
                StrokeKind::Inside,
            );
        }
        if self.cut {
            painter.multiply_opacity(0.45);
        }
        painter
    }
}

fn draw_grid_cell(
    ui: &mut Ui,
    entry: &Entry,
    palette: &Palette,
    show_extensions: bool,
    state: ItemVisualState,
    tile: bool,
    thumbnails: &mut ThumbnailStore,
) -> egui::Response {
    let size = if tile { TILE_CELL } else { ICON_CELL };
    let width = size.x.min(ui.max_rect().width());
    let (_, rect) = ui.allocate_space(vec2(width, size.y));
    let response = ui.interact(
        rect,
        ui.make_persistent_id(&entry.path),
        Sense::click_and_drag(),
    );
    let thumbnail = if ui.is_rect_visible(rect.expand(160.0)) {
        thumbnails.texture_for(&entry.path)
    } else {
        None
    };
    let painter = state.paint_background(ui, &response, palette, 4.0);
    let painter = &painter;
    let text_color = if entry.hidden {
        palette.text_hidden
    } else {
        palette.text
    };
    if tile {
        let badge = Rect::from_min_size(
            pos2(rect.left() + 8.0, rect.center().y - 14.0),
            vec2(28.0, 28.0),
        );
        if let Some(texture) = &thumbnail {
            painter.image(
                texture.id(),
                fit_rect(badge, texture.size()),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            draw_badge(painter, entry, badge, palette, 10.0);
        }
            let name_rect = Rect::from_min_max(
            pos2(rect.left() + 42.0, rect.top() + 8.0),
            pos2(rect.right() - 6.0, rect.bottom() - 6.0),
        );
        painter.with_clip_rect(name_rect).text(
            pos2(name_rect.left(), name_rect.top() + 3.0),
            Align2::LEFT_TOP,
            entry.display_name(show_extensions),
            FontId::proportional(12.0),
            text_color,
        );
        let type_rect = Rect::from_min_max(
            name_rect.min,
            pos2(
                name_rect.right() - if entry.one_drive.is_some() { 54.0 } else { 0.0 },
                name_rect.bottom(),
            ),
        );
        painter.with_clip_rect(type_rect).text(
            pos2(name_rect.left(), name_rect.top() + 22.0),
            Align2::LEFT_TOP,
            entry.type_label(),
            FontId::proportional(10.5),
            palette.text_weak,
        );
        draw_cloud_status(painter, entry, pos2(rect.right() - 42.0, name_rect.top() + 29.0), 48.0);
    } else {
        let badge =
            Rect::from_center_size(pos2(rect.center().x, rect.top() + 30.0), vec2(44.0, 44.0));
        if let Some(texture) = &thumbnail {
            painter.image(
                texture.id(),
                fit_rect(badge, texture.size()),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            draw_badge(painter, entry, badge, palette, 12.0);
        }
            draw_cloud_status(painter, entry, pos2(rect.right() - 39.0, rect.top() + 13.0), 48.0);
        let name_rect = Rect::from_min_max(
            pos2(rect.left() + 4.0, badge.bottom() + 4.0),
            pos2(rect.right() - 4.0, rect.bottom() - 2.0),
        );
        painter.with_clip_rect(name_rect).text(
            pos2(rect.center().x, name_rect.top() + 2.0),
            Align2::CENTER_TOP,
            entry.display_name(show_extensions),
            FontId::proportional(11.0),
            text_color,
        );
    }
    response
}

pub(crate) fn one_drive_visual(status: OneDriveStatus) -> (&'static str, &'static str, Color32) {
    match status {
        OneDriveStatus::OnlineOnly => ("☁", "온라인 전용", Color32::from_rgb(70, 150, 235)),
        OneDriveStatus::LocallyAvailable => {
            ("✓", "로컬 사용 가능", Color32::from_rgb(45, 165, 100))
        }
        OneDriveStatus::AlwaysAvailable => {
            ("✓", "항상 이 장치에 유지", Color32::from_rgb(30, 145, 75))
        }
        OneDriveStatus::NotInSync => ("↻", "동기화 미완료", Color32::from_rgb(225, 150, 45)),
    }
}

pub(crate) fn draw_one_drive_marker(painter: &Painter, center: egui::Pos2, status: OneDriveStatus) {
    let green = Color32::from_rgb(16, 137, 31);
    match status {
        OneDriveStatus::LocallyAvailable | OneDriveStatus::AlwaysAvailable => {
            if status == OneDriveStatus::AlwaysAvailable {
                painter.circle_filled(center, 5.1, green);
            } else {
                painter.circle_stroke(center, 5.1, Stroke::new(1.1, green));
            }
            let color = if status == OneDriveStatus::AlwaysAvailable { Color32::WHITE } else { green };
            painter.add(egui::Shape::line(vec![center + vec2(-2.4, 0.0), center + vec2(-0.5, 1.9), center + vec2(2.6, -1.8)], Stroke::new(1.0, color)));
        }
        OneDriveStatus::OnlineOnly => {
            let blue = Color32::from_rgb(0, 120, 212);
            let points = vec![vec2(-5.0, 2.0), vec2(-6.0, 0.0), vec2(-5.0, -2.0), vec2(-3.0, -2.5), vec2(-2.0, -4.0), vec2(1.0, -4.0), vec2(3.0, -2.0), vec2(5.0, -2.0), vec2(6.0, 0.0), vec2(5.0, 2.0), vec2(-5.0, 2.0)];
            painter.add(egui::Shape::line(points.into_iter().map(|p| center + p).collect(), Stroke::new(1.1, blue)));
        }
        OneDriveStatus::NotInSync => {
            let blue = Color32::from_rgb(0, 120, 212);
            for direction in [-1.0, 1.0] {
                let p = center + vec2(0.0, 2.5 * direction);
                painter.line_segment([p + vec2(-4.0, 0.0), p + vec2(4.0, 0.0)], Stroke::new(1.2, blue));
                painter.add(egui::Shape::line(vec![p + vec2(direction * 2.0, -2.0), p + vec2(direction * 4.0, 0.0), p + vec2(direction * 2.0, 2.0)], Stroke::new(1.2, blue)));
            }
        }
    }
}

fn draw_cloud_status(painter: &Painter, entry: &Entry, first: egui::Pos2, available: f32) {
    let mut x = first.x;
    let right = first.x - 8.0 + available;
    for (index, reference) in entry.one_drive_icons.iter().enumerate() {
        if x + 8.0 > right { break; }
        let ctx = painter.ctx();
        let pixels = (16.0 * ctx.pixels_per_point()).round() as u32;
        let id = egui::Id::unique(("cloud-status-icon", reference, pixels));
        let cached = ctx.data(|data| data.get_temp::<Option<TextureHandle>>(id));
        let texture = cached.unwrap_or_else(|| {
            let texture = winfinder_shell::status_icon(reference, pixels).map(|(rgba, width, height)| {
                ctx.load_texture(reference, egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba), TextureOptions::LINEAR)
            });
            ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        });
        if let Some(texture) = texture {
            painter.image(texture.id(), Rect::from_center_size(pos2(x, first.y), vec2(16.0, 16.0)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        } else if index == 0 && let Some(status) = entry.one_drive {
            draw_one_drive_marker(painter, pos2(x, first.y), status);
        }
        x += 18.0;
    }
    if entry.one_drive_icons.is_empty() && let Some(status) = entry.one_drive {
        draw_one_drive_marker(painter, first, status);
        if entry.one_drive_shared && available >= 34.0 {
            let center = first + vec2(18.0, 0.0);
            let gray = Color32::from_rgb(100, 110, 115);
            painter.circle_stroke(center + vec2(0.0, -2.5), 2.0, Stroke::new(1.0, gray));
            painter.add(egui::Shape::line(vec![center + vec2(-3.5, 4.0), center + vec2(-2.0, 1.0), center + vec2(2.0, 1.0), center + vec2(3.5, 4.0)], Stroke::new(1.0, gray)));
        }
    }
}

fn fit_rect(rect: Rect, texture_size: [usize; 2]) -> Rect {
    let width = texture_size[0].max(1) as f32;
    let height = texture_size[1].max(1) as f32;
    let scale = (rect.width() / width).min(rect.height() / height);
    Rect::from_center_size(rect.center(), vec2(width * scale, height * scale))
}

fn draw_badge(painter: &Painter, entry: &Entry, rect: Rect, palette: &Palette, font_size: f32) {
    painter.rect_filled(rect, 4.0, badge_color(entry));
    let label = if entry.is_dir {
        "D".to_string()
    } else {
        let ext = entry.extension.to_uppercase();
        if ext.is_empty() {
            "·".to_string()
        } else {
            ext.chars().take(3).collect()
        }
    };
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(font_size),
        palette.badge_text,
    );
}

fn column_width_scale(rect: Rect) -> f32 {
    (rect.width() - ColumnWidths::DEFAULT_STATUS_WIDTH).max(0.0)
}

fn columns_for(rect: Rect, columns: &ColumnWidths) -> (f32, f32, f32, f32) {
    let width = column_width_scale(rect);
    let name_right = rect.left() + width * columns.name;
    let status_right = name_right + columns.status;
    let date_right = status_right + width * columns.modified;
    let type_right = date_right + width * columns.kind;
    (name_right, status_right, date_right, type_right)
}

fn badge_color(entry: &Entry) -> Color32 {
    if entry.is_dir {
        return Color32::from_rgb(196, 154, 62);
    }
    match entry.extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" => {
            Color32::from_rgb(88, 140, 96)
        }
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => Color32::from_rgb(145, 96, 165),
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" => Color32::from_rgb(165, 88, 96),
        "pdf" => Color32::from_rgb(180, 72, 72),
        "zip" | "7z" | "rar" | "tar" | "gz" => Color32::from_rgb(120, 110, 90),
        "rs" | "py" | "js" | "ts" | "c" | "cpp" | "cs" | "go" | "java" | "sh" => {
            Color32::from_rgb(72, 110, 160)
        }
        "md" | "markdown" | "txt" | "log" => Color32::from_rgb(100, 110, 125),
        _ => Color32::from_rgb(86, 90, 98),
    }
}

pub(crate) fn format_time(time: Option<SystemTime>) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let datetime: chrono::DateTime<chrono::Local> = time.into();
    datetime.format("%Y-%m-%d %H:%M").to_string()
}

fn sort_label(sort: SortKey) -> &'static str {
    match sort {
        SortKey::Name => "이름",
        SortKey::Size => "크기",
        SortKey::Modified => "수정일",
        SortKey::Created => "만든 날짜",
        SortKey::Accessed => "액세스한 날짜",
        SortKey::Type => "유형",
    }
}

fn tab_count(pane: &Pane) -> usize {
    pane.tabs.len()
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().and_then(std::ffi::OsStr::to_str)
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(extension))
}

#[cfg(windows)]
fn consume_audio_shortcut(input: &mut egui::InputState) -> Option<AudioShortcut> {
    if !input.focused {
        return None;
    }
    let mut shortcut = None;
    input.events.retain(|event| {
        let egui::Event::Key { key, pressed: true, repeat, modifiers, .. } = event else {
            return true;
        };
        if !modifiers.matches_exact(Modifiers::CTRL) {
            return true;
        }
        let next = match key {
            Key::E => AudioShortcut::Encrypt,
            Key::D => AudioShortcut::Decrypt,
            _ => return true,
        };
        if !repeat && shortcut.is_none() {
            shortcut = Some(next);
        }
        false
    });
    shortcut
}

fn consume_pane_shortcut(input: &mut egui::InputState, pane_count: usize) -> Option<usize> {
    if !input.focused {
        return None;
    }
    let pane_for_digit = |key| match key {
        Key::Num1 => Some(0),
        Key::Num2 => Some(1),
        Key::Num3 => Some(2),
        Key::Num4 => Some(3),
        _ => None,
    };
    let mut target = None;
    input.events.retain(|event| {
        let egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            modifiers,
            ..
        } = event
        else {
            return true;
        };
        if !modifiers.matches_exact(Modifiers::CTRL) && !modifiers.matches_exact(Modifiers::COMMAND)
        {
            return true;
        }
        // A numpad key can report an arrow as its logical key with Num Lock off.
        let Some(index) = physical_key.and_then(pane_for_digit).or_else(|| pane_for_digit(*key))
        else {
            return true;
        };
        if index >= pane_count {
            return true;
        }
        target = Some(index);
        false
    });
    target
}

fn consume_tab_shortcuts(input: &mut egui::InputState) -> (bool, bool) {
    let mut previous = input.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab);
    let mut next = input.consume_key(Modifiers::COMMAND, Key::Tab);
    input.events.retain(|event| match event {
        egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } if modifiers.matches_exact(Modifiers::CTRL) => match key {
            Key::ArrowLeft => {
                previous = true;
                false
            }
            Key::ArrowRight => {
                next = true;
                false
            }
            _ => true,
        },
        _ => true,
    });
    (previous, next)
}

fn consume_down_shortcuts(input: &mut egui::InputState) -> (bool, bool, bool) {
    // egui ignores extra Alt/Shift modifiers when matching a shortcut.
    // Consume the modified key before the plain Down key.
    let enter_folder = input.consume_key(Modifiers::ALT, Key::ArrowDown);
    let extend_selection = input.consume_key(Modifiers::SHIFT, Key::ArrowDown);
    let move_selection = input.consume_key(Modifiers::NONE, Key::ArrowDown);
    (enter_folder, extend_selection, move_selection)
}

fn breadcrumb_label(path: &Path) -> String {
    let mut segments: Vec<String> = path
        .ancestors()
        .map(|ancestor| {
            ancestor
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| ancestor.display().to_string())
        })
        .collect();
    segments.reverse();
    segments.join(" › ")
}

fn expand_home(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        if let Some(home) = home {
            let rest = text.trim_start_matches('~').trim_start_matches(['/', '\\']);
            return if rest.is_empty() {
                home
            } else {
                home.join(rest)
            };
        }
    }
    path
}

fn unique_name(parent: &Path, base: &str) -> String {
    if !parent.join(base).exists() {
        return base.to_string();
    }
    for index in 2..10_000 {
        let candidate = format!("{base} ({index})");
        if !parent.join(&candidate).exists() {
            return candidate;
        }
    }
    base.to_string()
}

fn is_valid_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return false;
    }
    if trimmed.chars().any(|ch| {
        ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return false;
    }
    #[cfg(windows)]
    {
        let stem = trimmed
            .split('.')
            .next()
            .unwrap_or(trimmed)
            .to_ascii_uppercase();
        const RESERVED: &[&str] = &[
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ];
        if RESERVED.contains(&stem.as_str()) {
            return false;
        }
        if trimmed.ends_with('.') || trimmed.ends_with(' ') {
            return false;
        }
    }
    true
}

#[cfg(windows)]
fn attach_shell(
    cc: &eframe::CreationContext<'_>,
    drop_layout: Arc<Mutex<DropLayout>>,
    drop_tx: Sender<DropEvent>,
) -> Option<String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Err(error) = winfinder_shell::init() {
        return Some(format!("셸 초기화 실패: {error}"));
    }
    if let Ok(handle) = cc.window_handle()
        && let RawWindowHandle::Win32(win32) = handle.as_raw()
    {
        winfinder_shell::attach_window(win32.hwnd.get());
        let repaint = cc.egui_ctx.clone();
        let result = winfinder_shell::register_drop_target(
            move |x, y| drop_layout.lock().ok()?.site_at(x, y),
            move |event| {
                if drop_tx.send(event).is_ok() {
                    repaint.request_repaint();
                }
            },
        );
        if let Err(error) = result {
            return Some(format!("끌어다 놓기 초기화 실패: {error}"));
        }
        None
    } else {
        Some("창 핸들을 찾지 못해 셸 기능을 사용할 수 없습니다".to_string())
    }
}

#[cfg(not(windows))]
fn attach_shell(
    _cc: &eframe::CreationContext<'_>,
    _drop_layout: Arc<Mutex<DropLayout>>,
    _drop_tx: Sender<DropEvent>,
) -> Option<String> {
    let _ = winfinder_shell::init();
    None
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "pretendard".to_string(),
        Arc::new(FontData::from_static(include_bytes!(
            "../../../assets/fonts/Pretendard-Regular.otf"
        ))),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "pretendard".to_string());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .push("pretendard".to_string());
    ctx.set_fonts(fonts);
}

#[cfg(test)]
mod tests {
    #[test]
    fn saved_folder_remove_buttons_align_when_only_one_section_scrolls() {
        let ctx = egui::Context::default();
        let path = Path::new("example");
        let mut positions = [0.0; 2];
        for _ in 0..12 {
            ctx.run_ui(egui::RawInput::default(), |ui| {
                let right = 200.0;
                let mut scroll = ui.spacing().scroll;
                scroll.floating = false;
                let button_right = right - scroll.allocated_width();
                for (index, (name, top, bottom, rows)) in [
                    ("favorites", 8.0, 170.0, 1),
                    ("search-folders", 178.0, 280.0, 12),
                ]
                .into_iter()
                .enumerate()
                {
                    let area = Rect::from_min_max(pos2(8.0, top), pos2(right, bottom));
                    sidebar_section(ui, name, area, name, |ui| {
                        for row in 0..rows {
                            let (_, remove) =
                                saved_folder_row(ui, path, button_right, true, "해제");
                            if row == 0 {
                                positions[index] = remove.rect.right();
                            }
                        }
                    });
                }
            })
            .drop_without_applying_deltas();
        }
        assert!((positions[0] - positions[1]).abs() < 1.0, "{positions:?}");
    }

    #[test]
    fn deep_drive_tree_keeps_panel_width_and_allows_inward_resize() {
        let ctx = egui::Context::default();
        let mut drive_tree = DriveTree::new();
        let root = winfinder_core::roots().into_iter().next().unwrap();
        let long_path = root.join("W".repeat(180)).join("nested");
        let mut frame = |path: &Path, events| {
            let mut bounds = Rect::NOTHING;
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 560.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    bounds = sidebar_panel(ui, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            drive_tree.show(ui, Some(path));
                        });
                    })
                    .response
                    .rect;
                },
            )
            .drop_without_applying_deltas();
            bounds
        };
        let initial = frame(&root, vec![]);
        assert_eq!(frame(&long_path, vec![]).width(), initial.width());

        let edge = pos2(initial.right(), initial.center().y);
        let inward = edge - vec2(40.0, 0.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        frame(
            &long_path,
            vec![egui::Event::PointerMoved(edge), button(edge, true)],
        );
        frame(&long_path, vec![egui::Event::PointerMoved(inward)]);
        let resized = frame(&long_path, vec![button(inward, false)]);
        assert!(resized.width() < initial.width(), "sidebar did not shrink");
        assert_eq!(frame(&long_path, vec![]).width(), resized.width());
    }

    #[test]
    fn arrow_up_selects_parent_and_enter_opens_it_in_each_pane() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut session = winfinder_core::Session {
            preset: LayoutPreset::TwoByTwo,
            ..Default::default()
        };
        for (index, (pane, view)) in session.panes.iter_mut().zip(ViewMode::all()).enumerate() {
            let current = dir.path().join(index.to_string());
            std::fs::create_dir_all(current.join("first")).unwrap();
            pane.tabs[0].history = History::new(current);
            pane.tabs[0].view = view;
        }
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        let press = |app: &mut WinFinderApp, key: Key| {
            ctx.run_pass(
                egui::RawInput {
                    events: [true, false]
                        .map(|pressed| egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: Modifiers::NONE,
                        })
                        .into(),
                    ..Default::default()
                },
                |ctx| app.handle_shortcuts(ctx),
            )
            .drop_without_applying_deltas();
        };
        for _ in 0..app.panes.len() {
            let loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(loaded, &ctx);
        }

        for index in 0..app.panes.len() {
            app.active_pane = index;
            let previous = dir.path().join(index.to_string());
            press(&mut app, Key::ArrowDown);
            assert_eq!(app.selected_path(), Some(previous.join("first")));
            press(&mut app, Key::ArrowUp);
            assert!(app.panes[index].active_tab().parent_selected);
            assert!(app.selected_paths(index).is_empty());
            assert_eq!(
                app.panes[index].active_tab().history.current(),
                Some(&previous)
            );
            press(&mut app, Key::ArrowDown);
            assert_eq!(app.selected_path(), Some(previous.join("first")));
            press(&mut app, Key::ArrowUp);
            press(&mut app, Key::Enter);
            let loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(loaded, &ctx);
            let tab = app.panes[index].active_tab();
            assert_eq!(tab.history.current().map(PathBuf::as_path), Some(dir.path()));
            assert!(!tab.parent_selected);
            assert_eq!(app.selected_path(), Some(previous));
        }
        winfinder_shell::shutdown();
    }

    #[test]
    fn returning_to_parent_selects_and_reveals_the_previous_folder() {
        for (view_mode, kind) in [
            (ViewMode::Details, LoadKind::Navigate),
            (ViewMode::List, LoadKind::Back),
            (ViewMode::Icons, LoadKind::Forward),
            (ViewMode::Tiles, LoadKind::Navigate),
        ] {
            let ctx = egui::Context::default();
            let mut thumbnails = ThumbnailStore::new(ctx.clone());
            let parent = PathBuf::from("root").join("parent");
            let child = parent.join("folder-39");
            let mut history = History::new(parent.clone());
            history.push(child.clone());
            if kind == LoadKind::Forward {
                history = History::new(child.clone());
                history.push(parent.clone());
                history.back();
            }
            let mut tab = Tab::from_state(
                TabState {
                    history,
                    view: view_mode,
                    ..Default::default()
                },
                1,
            );
            let entries = (0..40)
                .map(|index| {
                    let name = format!("folder-{index:02}");
                    let mut entry = parent_entry(&parent.join(&name));
                    entry.name = name;
                    entry
                })
                .collect();
            tab.apply_loaded_entries(parent.clone(), kind, entries);
            assert_eq!(tab.history.current(), Some(&parent));
            assert_eq!(tab.selection.focus(), Some(child.as_path()));
            assert_eq!(tab.focus_index(), Some(39));
            let mut pane = Pane {
                tabs: vec![tab],
                active: 0,
                command: CommandInput::default(),
                tab_scroll: TabScroll::default(),
            };
            for _ in 0..3 {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 360.0))),
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            pane_contents(ui, &mut pane, 0, None, &mut thumbnails, &HashSet::new(), None);
                        });
                    },
                )
                .drop_without_applying_deltas();
            }
            let tab = pane.active_tab();
            assert!(
                tab.hit_rows
                    .iter()
                    .any(|(rect, path, _)| path == &child
                        && tab.content_rect.contains(rect.center())),
                "{view_mode:?}"
            );
        }
    }

    #[test]
    fn resizing_a_column_moves_its_right_edge_and_keeps_other_widths() {
        let edges = |rect, columns: &ColumnWidths| {
            let (name, status, date, kind) = columns_for(rect, columns);
            [name, status, date, kind]
        };
        for index in 0..4 {
            let ctx = egui::Context::default();
            let mut columns = ColumnWidths::default();
            let mut frame = |events| {
                let mut rect = Rect::NOTHING;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 150.0))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            rect = Rect::from_min_size(
                                ui.cursor().min,
                                vec2(ui.available_width(), HEADER_HEIGHT),
                            );
                            let palette = Palette::from_visuals(ui.visuals());
                            draw_header(ui, &palette, &mut columns, SortKey::Name, false);
                        });
                    },
                )
                .drop_without_applying_deltas();
                (rect, edges(rect, &columns))
            };
            let (rect, before) = frame(vec![]);
            let origin = pos2(before[index], rect.center().y);
            frame(vec![egui::Event::PointerMoved(origin)]);
            frame(vec![egui::Event::PointerButton {
                pos: origin,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            }]);
            let (_, after) = frame(vec![egui::Event::PointerMoved(origin + vec2(20.0, 0.0))]);
            for (boundary, (start, end)) in before.into_iter().zip(after).enumerate() {
                let expected_delta = if boundary < index { 0.0 } else { 20.0 };
                assert!(
                    (end - start - expected_delta).abs() < 0.1,
                    "{index}, {boundary}"
                );
            }
        }
    }

    #[test]
    fn file_views_distinguish_rename_holds_from_drags_and_stay_within_the_pane() {
        for view_mode in [
            ViewMode::Details,
            ViewMode::List,
            ViewMode::Icons,
            ViewMode::Tiles,
        ] {
            let ctx = egui::Context::default();
            let mut thumbnails = ThumbnailStore::new(ctx.clone());
            let current_path = PathBuf::from("long-directory-name".repeat(10))
                .join("nested-directory-name".repeat(10));
            let name = "long-folder-name".repeat(10);
            let path = current_path.join(&name);
            let mut tab = Tab::from_state(
                TabState {
                    history: History::new(current_path.clone()),
                    view: view_mode,
                    ..Default::default()
                },
                1,
            );
            tab.apply_entries(vec![Entry {
                name,
                path: path.clone(),
                is_dir: true,
                size: 0,
                modified: None,
                created: None,
                accessed: None,
                attributes: 0,
                hidden: false,
                extension: String::new(),
                one_drive: None,
            one_drive_shared: false,
            one_drive_icons: Vec::new(),
            }]);
            let mut pane = Pane {
                tabs: vec![tab],
                active: 0,
                command: CommandInput::default(),
                tab_scroll: TabScroll::default(),
            };
            let mut frame = |time, events| {
                let mut actions = Vec::new();
                let mut row = Rect::NOTHING;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(155.0, 400.0))),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            let bounds = ui.max_rect();
                            actions = pane_contents(
                                ui,
                                &mut pane,
                                0,
                                None,
                                &mut thumbnails,
                                &HashSet::new(),
                                None,
                            );
                            assert!(
                                ui.min_rect().right() <= bounds.right() + 1.0,
                                "{view_mode:?}"
                            );
                            let tab = pane.active_tab();
                            row = tab
                                .hit_rows
                                .iter()
                                .find(|(_, row_path, _)| row_path == &path)
                                .unwrap_or_else(|| {
                                    panic!(
                                        "{view_mode:?}: no visible row in {:?}",
                                        tab.content_rect
                                    )
                                })
                                .0;
                        });
                    },
                )
                .drop_without_applying_deltas();
                (row, actions)
            };

            let row = frame(0.0, vec![]).0;
            let origin = row.center();
            let destination = origin + vec2(0.0, 12.0);
            frame(
                1.0,
                vec![
                    egui::Event::PointerMoved(origin),
                    egui::Event::PointerButton {
                        pos: origin,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
            let (_, actions) = frame(1.1, vec![egui::Event::PointerMoved(destination)]);
            assert!(
                actions.iter().any(|action| matches!(
                    action, Action::StartDrag(paths) if paths.as_slice() == [path.as_path()]
                )),
                "{view_mode:?}"
            );
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Modifiers::NONE,
            };
            frame(1.2, vec![button(destination, false)]);
            frame(
                2.0,
                vec![egui::Event::PointerMoved(origin), button(origin, true)],
            );
            assert!(frame(2.5, vec![]).1.is_empty(), "{view_mode:?}");
            let (_, actions) = frame(2.61, vec![]);
            assert!(
                actions
                    .iter()
                    .any(|action| matches!(action, Action::Rename(target) if target == &path)),
                "{view_mode:?}"
            );
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, Action::StartDrag(_)))
            );
            assert!(
                frame(2.7, vec![button(origin, false)]).1.is_empty(),
                "{view_mode:?}"
            );
        }
    }

    #[test]
    fn file_views_allow_background_right_click_after_the_last_row() {
        for (view_mode, row_height) in [
            (ViewMode::Details, ROW_HEIGHT),
            (ViewMode::List, ROW_HEIGHT),
            (ViewMode::Icons, ICON_CELL.y),
            (ViewMode::Tiles, TILE_CELL.y),
        ] {
            let ctx = egui::Context::default();
            let mut thumbnails = ThumbnailStore::new(ctx.clone());
            let current_path = PathBuf::from("root").join("folder");
            let mut tab = Tab::from_state(
                TabState {
                    history: History::new(current_path.clone()),
                    view: view_mode,
                    ..Default::default()
                },
                1,
            );
            tab.apply_entries(
                (0..40)
                    .map(|index| {
                        let name = format!("folder-{index:02}");
                        let mut entry = parent_entry(&current_path.join(&name));
                        entry.name = name;
                        entry
                    })
                    .collect(),
            );
            tab.scroll = 10_000.0;
            let mut pane = Pane {
                tabs: vec![tab],
                active: 0,
                command: CommandInput::default(),
                tab_scroll: TabScroll::default(),
            };
            let mut frame = |events| {
                let mut actions = Vec::new();
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 360.0))),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        egui::CentralPanel::default().show(ui, |ui| {
                            actions = pane_contents(
                                ui,
                                &mut pane,
                                0,
                                None,
                                &mut thumbnails,
                                &HashSet::new(),
                                None,
                            );
                        });
                    },
                )
                .drop_without_applying_deltas();
                let tab = pane.active_tab();
                (tab.content_rect, tab.hit_rows.last().cloned(), actions)
            };
            frame(vec![]);
            let (files, last, _) = frame(vec![]);
            let (last_rect, path, _) = last.expect("the last folder should be visible");
            assert_eq!(path, current_path.join("folder-39"));
            assert!(files.bottom() - last_rect.bottom() >= row_height - 1.0);

            let pos = pos2(files.center().x, last_rect.bottom() + row_height / 2.0);
            let secondary_button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            frame(vec![secondary_button(true)]);
            let (_, _, actions) = frame(vec![secondary_button(false)]);
            assert!(
                actions.iter().any(|action| matches!(
                    action,
                    Action::ShellMenu { paths, background: Some(path) }
                        if paths.is_empty() && path == &current_path
                )),
                "{view_mode:?}"
            );
        }
    }

    #[test]
    fn drop_sites_respect_client_scale_and_visible_pane_bounds() {
        let pane = DropPane {
            index: 1,
            bounds: Rect::from_min_max(pos2(100.0, 50.0), pos2(300.0, 200.0)),
            path: PathBuf::from("folder"),
            folders: vec![(
                Rect::from_min_max(pos2(100.0, 50.0), pos2(300.0, 75.0)),
                PathBuf::from("folder").join("subfolder"),
            )],
        };
        let layout = DropLayout {
            pixels_per_point: 1.5,
            panes: vec![pane],
        };
        assert_eq!(
            layout.site_at(180, 90),
            Some(DropSite {
                pane: 1,
                path: PathBuf::from("folder").join("subfolder"),
            })
        );
        assert_eq!(layout.site_at(180, 150).unwrap().path, Path::new("folder"));
        assert!(layout.site_at(120, 90).is_none());
        assert!(layout.site_at(180, 60).is_none());
    }

    #[test]
    fn folder_tab_close_waits_for_continuous_hover_without_resizing_the_tab() {
        let ctx = egui::Context::default();
        let mut hover_since = None;
        let mut frame = |time, can_close, events| {
            let mut bounds = [Rect::NOTHING; 2];
            let mut clicked = [false; 2];
            let mut tab_dragging = false;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 280.0))),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let (tab, close) =
                            folder_tab_button(ui, "Folder tab", false, can_close, &mut hover_since);
                        let close = close.unwrap();
                        bounds = [tab.rect, close.rect];
                        clicked = [tab.clicked(), close.clicked()];
                        tab_dragging = tab.dragged();
                    });
                },
            );
            let has_cross = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "×")
            });
            output.drop_without_applying_deltas();
            (bounds, clicked, has_cross, tab_dragging)
        };
        let pointer = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let (bounds, _, has_cross, _) = frame(0.0, true, vec![]);
        assert!(!has_cross);
        let close = bounds[1].center();
        let label = pos2(bounds[0].left() + 9.0, close.y);
        assert!(!frame(1.0, true, vec![egui::Event::PointerMoved(label)]).2);
        assert!(!frame(2.0, true, vec![egui::Event::PointerMoved(close)]).2);
        assert!(!frame(2.99, true, vec![]).2);
        let (on_hover, _, has_cross, _) = frame(3.0, true, vec![]);
        assert!(has_cross);
        assert_eq!(bounds, on_hover);

        frame(3.1, true, vec![pointer(close, true)]);
        assert_eq!(
            frame(3.2, true, vec![pointer(close, false)]).1,
            [false, true]
        );

        frame(3.3, true, vec![pointer(close, true)]);
        assert!(!frame(3.4, true, vec![egui::Event::PointerMoved(label)]).3);
        assert_eq!(
            frame(3.5, true, vec![pointer(label, false)]).1,
            [false, false]
        );
        frame(3.6, true, vec![pointer(label, true)]);
        assert_eq!(
            frame(3.7, true, vec![pointer(label, false)]).1,
            [true, false]
        );

        assert!(!frame(4.0, true, vec![egui::Event::PointerGone]).2);
        assert!(!frame(5.0, true, vec![egui::Event::PointerMoved(close)]).2);
        frame(5.1, true, vec![pointer(close, true)]);
        assert_eq!(
            frame(5.2, true, vec![pointer(close, false)]).1,
            [true, false]
        );
        assert!(!frame(6.9, false, vec![]).2);
        assert!(frame(7.0, false, vec![]).2);
        frame(7.1, false, vec![pointer(close, true)]);
        let (_, clicked, has_cross, _) = frame(7.2, false, vec![pointer(close, false)]);
        assert!(has_cross);
        assert!(!clicked[1]);
        assert!(!frame(7.3, false, vec![egui::Event::PointerGone]).2);
    }

    #[test]
    fn overflowing_tab_scrollbar_uses_a_separate_row_only_on_hover() {
        let ctx = egui::Context::default();
        let mut thumbnails = ThumbnailStore::new(ctx.clone());
        let mut pane = Pane {
            tabs: (1..=10)
                .map(|id| {
                    Tab::from_state(
                        TabState {
                            history: History::new(PathBuf::from(format!("Folder {id}"))),
                            ..Default::default()
                        },
                        id,
                    )
                })
                .collect(),
            active: 0,
            command: CommandInput::default(),
            tab_scroll: TabScroll::default(),
        };
        let mut frame = |time, events| {
            let mut top = 0.0;
            let mut actions = Vec::new();
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(340.0, 420.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        actions =
                            pane_contents(ui, &mut pane, 0, None, &mut thumbnails, &HashSet::new(), None);
                        top = pane.active_tab().content_rect.top();
                    });
                },
            )
            .drop_without_applying_deltas();
            (top, pane.tab_scroll.scrollbar, actions)
        };
        let (before, hidden, _) = frame(0.0, vec![]);
        assert!(hidden.is_none());
        let first_tab = pos2(24.0, 16.0);
        assert!(frame(0.1, vec![egui::Event::PointerMoved(first_tab)]).1.is_none());
        assert!(frame(0.6, vec![egui::Event::PointerGone]).1.is_none());
        assert!(frame(0.7, vec![egui::Event::PointerMoved(first_tab)]).1.is_none());
        assert!(frame(1.29, vec![]).1.is_none());
        let (expanded, scrollbar, _) = frame(1.31, vec![]);
        let scrollbar = scrollbar.unwrap();
        assert!(scrollbar.top() > first_tab.y);
        assert!((expanded - before - scrollbar.height()).abs() < 0.5);
        let track = pos2(scrollbar.right() - 8.0, scrollbar.bottom() - 2.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: track,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        assert_eq!(
            frame(1.4, vec![egui::Event::PointerMoved(track)]).1,
            Some(scrollbar)
        );
        frame(1.5, vec![button(true)]);
        let (still_expanded, _, actions) = frame(1.6, vec![button(false)]);
        assert_eq!(still_expanded, expanded);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, Action::SwitchTab(_) | Action::MoveTab { .. }))
        );
        let (restored, hidden, _) = frame(1.7, vec![egui::Event::PointerGone]);
        assert!(hidden.is_none());
        assert!((restored - before).abs() < 0.5);
    }

    #[test]
    fn tab_scrollbar_window_resize_preserves_the_saved_height() {
        let ctx = egui::Context::default();
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            winfinder_core::Session::default(),
            true,
        );
        let mut frame = |height, desired_rows| {
            let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, height));
            let mut input = egui::RawInput {
                screen_rect: Some(bounds),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .inner_rect = Some(bounds);
            let mut applied_rows = [0.0; 2];
            let output = ctx.run_ui(input, |_| {
                app.update_window_state(&ctx);
                applied_rows = app.applied_tab_scrollbar_rows(&ctx);
                app.resize_for_tab_scrollbars(&ctx, desired_rows);
            });
            let heights = output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .filter_map(|command| match command {
                    egui::ViewportCommand::InnerSize(size) => Some(size.y),
                    _ => None,
                })
                .collect::<Vec<_>>();
            output.drop_without_applying_deltas();
            (app.window_state.height, applied_rows, heights)
        };
        assert_eq!(frame(600.0, [0.0, 14.0]), (600.0, [0.0, 0.0], vec![614.0]));
        assert_eq!(frame(600.0, [0.0, 14.0]), (600.0, [0.0, 0.0], vec![]));
        assert_eq!(frame(614.0, [0.0, 0.0]), (600.0, [0.0, 14.0], vec![600.0]));
        assert_eq!(frame(600.0, [0.0, 0.0]), (600.0, [0.0, 0.0], vec![]));
        winfinder_shell::shutdown();
    }

    #[test]
    fn dropping_a_tab_keeps_the_active_tab_and_tab_state() {
        use super::*;

        let ctx = egui::Context::default();
        let mut thumbnails = ThumbnailStore::new(ctx.clone());
        let mut pane = Pane {
            tabs: (1..=3)
                .map(|id| {
                    let state = TabState {
                        history: History::new(PathBuf::from(format!("Tab {id}"))),
                        ..TabState::default()
                    };
                    Tab::from_state(state, id)
                })
                .collect(),
            active: 1,
            command: CommandInput::default(),
            tab_scroll: TabScroll::default(),
        };
        pane.tabs[0]
            .selection
            .select_only(PathBuf::from("selected.txt"));
        pane.tabs[0].generation = 8;
        let mut frame = |events| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 420.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    for action in
                        pane_contents(ui, &mut pane, 0, None, &mut thumbnails, &HashSet::new(), None)
                    {
                        if let Action::MoveTab { id, insert_at } = action {
                            pane.move_tab(id, insert_at);
                        }
                    }
                });
            })
            .drop_without_applying_deltas();
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        let first_tab = pos2(24.0, 16.0);
        let end_of_strip = pos2(320.0, 16.0);
        let outside = pos2(185.0, 120.0);
        frame(vec![]);
        frame(vec![
            egui::Event::PointerMoved(first_tab),
            button(first_tab, true),
        ]);
        frame(vec![egui::Event::PointerMoved(outside)]);
        frame(vec![button(outside, false)]);
        frame(vec![
            egui::Event::PointerMoved(first_tab),
            button(first_tab, true),
        ]);
        frame(vec![egui::Event::PointerMoved(end_of_strip)]);
        frame(vec![button(end_of_strip, false)]);
        assert_eq!(
            pane.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>(),
            [2, 3, 1]
        );
        assert_eq!(pane.active_tab().id, 2);
        assert_eq!(pane.tabs[2].generation, 8);
        assert_eq!(
            pane.tabs[2].selection.focus(),
            Some(Path::new("selected.txt"))
        );
        assert!(pane.move_tab(2, pane.tabs.len()));
        assert_eq!(pane.active_tab().id, 2);
        assert!(!pane.move_tab(2, pane.tabs.len()));
    }

    #[cfg(windows)]
    #[test]
    fn command_runs_in_selected_folder_and_preserves_cmd_syntax() {
        use super::run_terminal_command;
        let folder =
            std::env::temp_dir().join(format!("winfinder cmd test {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let output = folder.join("result file.txt");
        let mut child = run_terminal_command(
            &folder,
            "echo first & echo second > \"result file.txt\" & exit",
        )
        .unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(std::fs::read_to_string(&output).unwrap().trim(), "second");
        std::fs::remove_file(output).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }

    use super::*;

    #[test]
    fn preview_format_arrows_cycle_and_skip_document_handlers() {
        assert!(matches!(
            PreviewFormat::Automatic.step(1),
            PreviewFormat::Text
        ));
        assert!(matches!(PreviewFormat::Text.step(1), PreviewFormat::Hex));
        assert!(matches!(
            PreviewFormat::Hex.step(1),
            PreviewFormat::Automatic
        ));
        assert!(matches!(
            PreviewFormat::Automatic.step(-1),
            PreviewFormat::Hex
        ));
        assert!(matches!(PreviewFormat::Hex.step(-1), PreviewFormat::Text));
        assert!(matches!(
            PreviewFormat::Text.step(-1),
            PreviewFormat::Automatic
        ));
        for path in [
            "file.PDF",
            "file.docx",
            "file.XLSX",
            "file.pptx",
            "file.vsdx",
        ] {
            assert!(!supports_format_shortcuts(Path::new(path)), "{path}");
        }
        assert!(supports_format_shortcuts(Path::new("file.txt")));
    }

    #[test]
    fn automatic_reader_extensions_bypass_shell_preview_handlers() {
        for extension in ["asc", "blf", "d", "hex", "bin", "dll", "exe", "WAV"] {
            assert!(automatic_preview_uses_internal_reader(Path::new(&format!(
                "sample.{extension}"
            ))));
        }
        assert!(!automatic_preview_uses_internal_reader(Path::new(
            "sample.pdf"
        )));
    }

    #[test]
    fn text_clipboard_shortcuts_become_egui_events() {
        let modifiers = Modifiers::CTRL | Modifiers::COMMAND;
        let shortcut = |physical_key| egui::Event::Key {
            key: Key::K,
            physical_key: Some(physical_key),
            pressed: true,
            repeat: false,
            modifiers,
        };
        let mut events = vec![shortcut(Key::C), shortcut(Key::V)];
        normalize_text_clipboard_events(&mut events, || Some("검색어\r\nERROR".to_owned()));
        assert_eq!(
            events,
            [egui::Event::Copy, egui::Event::Paste("검색어\nERROR".to_owned())]
        );
    }

    #[test]
    fn ctrl_c_copies_only_the_dragged_preview_text_in_the_child_viewport() {
        use crate::preview_filter::{RowNumber, preview_row};

        let ctx = egui::Context::default();
        let viewport_id = egui::ViewportId::from_hash_of("winfinder-preview");
        let frame = |mut events: Vec<egui::Event>, modifiers| {
            let mut rect = Rect::NOTHING;
            let mut width = 0.0;
            events.insert(0, egui::Event::ModifiersChanged(modifiers));
            let mut raw = egui::RawInput {
                viewport_id,
                events,
                ..Default::default()
            };
            raw.viewports.insert(
                viewport_id,
                egui::ViewportInfo {
                    parent: Some(egui::ViewportId::ROOT),
                    focused: Some(true),
                    ..Default::default()
                },
            );
            let output = ctx.run_ui(raw, |ui| {
                ui.input_mut(route_text_clipboard);
                egui::CentralPanel::default().show(ui, |ui| {
                    let font = FontId::monospace(12.0);
                    width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, 'a'));
                    ui.push_id(("filter-row", 0), |ui| {
                        rect =
                            preview_row(ui, 18.0, &font, "abcdefgh", RowNumber::Original(123)).rect;
                    });
                });
            });
            let copied = output.platform_output.commands.iter().find_map(|command| {
                if let egui::OutputCommand::CopyText(text) = command {
                    Some(text.clone())
                } else {
                    None
                }
            });
            output.drop_without_applying_deltas();
            (rect, width, copied)
        };
        let (rect, width, _) = frame(vec![], Modifiers::NONE);
        let start = pos2(rect.left() + 2.0 * width, rect.center().y);
        let end = pos2(rect.left() + 6.0 * width, rect.center().y);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        frame(
            vec![egui::Event::PointerMoved(start), button(start, true)],
            Modifiers::NONE,
        );
        frame(vec![egui::Event::PointerMoved(end)], Modifiers::NONE);
        frame(vec![button(end, false)], Modifiers::NONE);
        let (_, _, copied) = frame(
            vec![egui::Event::Key {
                key: Key::K,
                physical_key: Some(Key::C),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            }],
            Modifiers::CTRL,
        );
        assert_eq!(copied.as_deref(), Some("cdef"));
    }

    fn down_shortcut_for(modifiers: Modifiers) -> (bool, bool, bool) {
        let ctx = egui::Context::default();
        let mut actual = None;
        let mut output = ctx.run_pass(
            egui::RawInput {
                events: vec![
                    egui::Event::ModifiersChanged(modifiers),
                    egui::Event::Key {
                        key: Key::ArrowDown,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                ],
                ..Default::default()
            },
            |ctx| actual = Some(ctx.input_mut(consume_down_shortcuts)),
        );
        output.textures_delta.clear();
        actual.unwrap()
    }

    #[test]
    fn alt_down_enters_folder_without_moving_selection() {
        assert_eq!(down_shortcut_for(Modifiers::ALT), (true, false, false));
        assert_eq!(down_shortcut_for(Modifiers::NONE), (false, false, true));
        assert_eq!(down_shortcut_for(Modifiers::SHIFT), (false, true, false));
    }

    #[cfg(windows)]
    #[test]
    fn audio_transfer_shortcuts_require_exact_control_and_foreground_focus() {
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        for (key, modifiers, focused, expected) in [
            (Key::E, ctrl, true, Some(AudioShortcut::Encrypt)),
            (Key::D, ctrl, true, Some(AudioShortcut::Decrypt)),
            (Key::D, Modifiers::ALT, true, None),
            (Key::E, ctrl | Modifiers::SHIFT, true, None),
            (Key::D, ctrl | Modifiers::ALT, true, None),
            (Key::E, ctrl, false, None),
        ] {
            let ctx = egui::Context::default();
            let key_event = egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            };
            for expected in [expected, None] {
                let raw = egui::RawInput {
                    focused,
                    events: vec![key_event.clone()],
                    ..Default::default()
                };
                ctx.run_ui(raw, |ui| {
                    assert_eq!(ui.input_mut(consume_audio_shortcut), expected);
                })
                .drop_without_applying_deltas();
            }
        }
    }

    #[test]
    fn preview_arrows_follow_the_opening_pane_and_ignore_older_file_loads() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let make_file = |name| {
            let path = directory.path().join(name);
            std::fs::write(&path, "preview sample").unwrap();
            path
        };
        let first = make_file("first.txt");
        let second = make_file("second.pdf");
        let third = make_file("third.docx");
        std::fs::create_dir(directory.path().join("folder")).unwrap();
        let mut session = winfinder_core::Session {
            preset: LayoutPreset::OneByTwo,
            ..Default::default()
        };
        for pane in &mut session.panes {
            pane.tabs[0].history = History::new(directory.path().to_owned());
        }
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        for _ in 0..app.panes.len() {
            let loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(loaded, &ctx);
        }
        let (results, receiver) = channel();
        app.preview_rx = receiver;
        app.panes[1].active_tab_mut().selection_mut().select_only(first.clone());
        app.active_pane = 1;
        app.show_preview(&ctx);
        app.preview.zoom_steps = 2;
        let size = app.preview.initial_size;
        let first_generation = app.preview.generation;
        assert!(!app.step_preview(&ctx, &[PreviewDirection::Previous]));
        assert_eq!(app.preview.path.as_ref(), Some(&first));

        app.active_pane = 0;
        assert!(app.step_preview(&ctx, &[PreviewDirection::Next]));
        assert_eq!(app.active_pane, 1);
        assert_eq!(app.selected_path().as_ref(), Some(&second));
        assert!(app.panes[1].active_tab().reveal_selection);
        let second_generation = app.preview.generation;
        assert!(app.step_preview(&ctx, &[PreviewDirection::Next]));
        assert!(!app.step_preview(&ctx, &[PreviewDirection::Next]));
        assert_eq!(app.selected_path().as_ref(), Some(&third));
        assert_eq!(app.preview.path.as_ref(), Some(&third));
        assert_eq!(app.preview.zoom_steps, 2);
        assert_eq!(app.preview.initial_size, size);
        assert!(app.preview.open);

        let generation = app.preview.generation;
        results
            .send((generation, third, Preview::Error("third".into())))
            .unwrap();
        results
            .send((second_generation, second, Preview::Error("stale".into())))
            .unwrap();
        results
            .send((first_generation, first, Preview::Error("stale".into())))
            .unwrap();
        app.poll_events(&ctx);
        assert!(matches!(&app.preview.content, Some(Preview::Error(message)) if message == "third"));
    }

    #[test]
    fn wav_preview_keeps_axes_through_mixed_file_navigation_and_resets_when_reopened() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let make_wav = |name, rate, frames| {
            let path = directory.path().join(name);
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels: 1,
                    sample_rate: rate,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
            )
            .unwrap();
            for _ in 0..frames {
                writer.write_sample(8192_i16).unwrap();
            }
            writer.finalize().unwrap();
            path
        };
        let first = make_wav("01-first.wav", 8000, 16000);
        let text = directory.path().join("02-middle.txt");
        std::fs::write(&text, "other preview").unwrap();
        let second = make_wav("03-second.WAV", 16000, 4000);

        let mut session = winfinder_core::Session::default();
        for pane in &mut session.panes {
            pane.tabs[0].history = History::new(directory.path().to_owned());
        }
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        for _ in 0..app.panes.len() {
            let loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(loaded, &ctx);
        }
        let wait_for_axes = |app: &mut WinFinderApp| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.preview.wav.poll();
                if let Some(axes) = app.preview.wav.test_axes() {
                    break axes;
                }
                assert!(Instant::now() < deadline, "missing WAV header result");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        app.panes[0].active_tab_mut().selection_mut().select_only(first.clone());
        app.handle_space(&ctx, |_, _| panic!("selected a folder"));
        assert_eq!(wait_for_axes(&mut app), (2.0, 1.0, 0.0, 2.0));
        app.preview.wav.set_test_scale(0.5, 0.25);

        assert!(app.step_preview(&ctx, &[PreviewDirection::Next]));
        assert_eq!(app.preview.path.as_ref(), Some(&text));
        assert!(!app.preview.wav.active());
        assert!(app.step_preview(&ctx, &[PreviewDirection::Next]));
        assert_eq!(app.preview.path.as_ref(), Some(&second));
        assert_eq!(wait_for_axes(&mut app), (0.5, 0.25, 0.0, 0.25));

        for direction in [
            PreviewDirection::Previous,
            PreviewDirection::Previous,
            PreviewDirection::Next,
            PreviewDirection::Next,
        ] {
            assert!(app.step_preview(&ctx, &[direction]));
        }
        assert_eq!(wait_for_axes(&mut app), (0.5, 0.25, 0.0, 0.25));
        assert_eq!(app.preview.path.as_ref(), Some(&second));

        app.close_preview();
        app.handle_space(&ctx, |_, _| panic!("selected a folder"));
        assert_eq!(wait_for_axes(&mut app), (0.25, 1.0, 0.0, 0.25));
        app.close_preview();
    }

    #[test]
    fn space_opens_properties_for_a_folder_and_toggles_preview_for_a_file() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder");
        let file = directory.path().join("sample.txt");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&file, "preview sample").unwrap();

        let mut session = winfinder_core::Session::default();
        for pane in &mut session.panes {
            pane.tabs[0].history = History::new(directory.path().to_owned());
        }
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        app.panes[0].active_tab_mut().selection.select_only(folder.clone());
        let mut opened = false;
        app.handle_space(&ctx, |_, paths| {
            assert_eq!(paths, std::slice::from_ref(&folder));
            opened = true;
        });
        assert!(opened);
        assert!(!app.preview.open);

        app.panes[0].active_tab_mut().selection.select_only(file.clone());
        app.handle_space(&ctx, |_, _| panic!("Space on a file should open the preview"));
        assert!(app.preview.open);
        assert_eq!(app.preview.path.as_ref(), Some(&file));
        app.handle_space(&ctx, |_, _| panic!("Space should close the file preview"));
        assert!(!app.preview.open);
    }

    #[test]
    fn requested_behaviors_navigation_does_not_wait_for_cloud_status() {
        let ctx = egui::Context::default();
        let first = tempfile::tempdir().unwrap();
        let next = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join("first.txt"), b"first").unwrap();
        let destination = next.path().join("next.txt");
        std::fs::write(&destination, b"next").unwrap();
        let mut session = winfinder_core::Session::default();
        for pane in &mut session.panes { pane.tabs[0].history = History::new(first.path().to_owned()); }
        let mut app = WinFinderApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), session, true);
        for _ in 0..app.panes.len() {
            let event = app.load_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            app.apply_load_event(event, &ctx);
        }
        let (started_tx, started_rx) = channel();
        let (release_tx, release_rx) = channel();
        let (cloud_tx, cloud_rx) = cloud_status_worker_with(ctx.clone(), move |entries, _| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            for entry in entries { entry.one_drive_shared = true; entry.one_drive_icons = vec!["old-icon".into()]; }
        });
        app.cloud_tx = cloud_tx;
        app.cloud_rx = cloud_rx;
        let tab = app.panes[0].active_tab_mut();
        tab.entries[0].one_drive = Some(OneDriveStatus::AlwaysAvailable);
        let id = tab.id;
        let old_generation = tab.cloud_generation.load(Ordering::Acquire);
        app.request_cloud_status(id);
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // The shell lookup is deliberately blocked until after navigation completes.
        app.navigate(&ctx, 0, next.path().to_owned());
        let event = app.load_rx.recv_timeout(Duration::from_secs(2)).expect("navigation must publish without waiting for shell status");
        app.apply_load_event(event, &ctx);
        assert!(!app.panes[0].active_tab().loading);
        assert_eq!(app.panes[0].active_tab().history.current(), Some(&next.path().to_owned()));
        assert!(app.panes[0].active_tab().entries.iter().any(|entry| entry.path == destination));
        release_tx.send(()).unwrap();
        let mut stale = app.panes[0].active_tab().entries[0].clone();
        stale.one_drive_shared = true;
        stale.one_drive_icons = vec!["stale-icon".into()];
        app.apply_cloud_event(CloudEvent { tab_id: id, generation: old_generation, entries: vec![stale], complete: true });
        assert!(app.panes[0].active_tab().entries[0].one_drive_icons.is_empty());
        assert!(!app.panes[0].active_tab().entries[0].one_drive_shared);
    }

    #[cfg(windows)]
    #[test]
    fn requested_behaviors_native_status_icons_fit_side_by_side() {
        let ctx = egui::Context::default();
        let mut entry = parent_entry(Path::new("status-test"));
        entry.one_drive = Some(OneDriveStatus::AlwaysAvailable);
        entry.one_drive_icons = vec![
            "%systemroot%\\system32\\imageres.dll,-1405".into(),
            "%systemroot%\\system32\\imageres.dll,-1400".into(),
        ];
        let output = ctx.run_pass(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("status-test")));
            draw_cloud_status(&painter, &entry, pos2(20.0, 20.0), 44.0);
        });
        let images: Vec<_> = output.shapes.iter().filter_map(|shape| {
            if let egui::Shape::Mesh(mesh) = &shape.shape { Some(mesh) } else { None }
        }).collect();
        assert_eq!(images.len(), 2, "both native resource icons must be visible");
        assert_ne!(images[0].texture_id, images[1].texture_id);
        assert!(images[0].calc_bounds().right() <= images[1].calc_bounds().left());
        assert!(images[1].calc_bounds().right() <= 56.0);
        output.drop_without_applying_deltas();
    }

    #[test]
    fn requested_behaviors_idle_and_click_refresh() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let mut session = winfinder_core::Session { preset: LayoutPreset::OneByTwo, ..Default::default() };
        for pane in &mut session.panes { pane.tabs[0].history = History::new(directory.path().to_owned()); }
        let mut app = WinFinderApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), session, true);
        for _ in 0..app.panes.len() {
            let event = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(event, &ctx);
        }
        let output = ctx.run_pass(egui::RawInput::default(), |ctx| app.refresh_visible_panes(ctx));
        assert!(output.viewport_output[&egui::ViewportId::ROOT].repaint_delay <= AUTO_REFRESH);
        output.drop_without_applying_deltas();
        let file = directory.path().join("external.txt");
        std::fs::write(&file, b"external").unwrap();
        app.panes[1].active_tab_mut().content_rect = Rect::from_min_size(pos2(100.0, 100.0), vec2(200.0, 200.0));
        let position = pos2(150.0, 150.0);
        let events = vec![egui::Event::PointerMoved(position),
            egui::Event::PointerButton { pos: position, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
            egui::Event::PointerButton { pos: position, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }];
        ctx.run_pass(egui::RawInput { events, ..Default::default() }, |ctx| app.refresh_visible_panes(ctx)).drop_without_applying_deltas();
        assert!(app.panes[1].active_tab().loading);
        while app.panes[1].active_tab().loading {
            let event = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(event, &ctx);
        }
        assert!(app.panes[1].active_tab().entries.iter().any(|entry| entry.path == file));
        let copied = directory.path().join("copied.txt");
        std::fs::write(&copied, b"copied").unwrap();
        app.operations = 1;
        app.op_tx.send(OpResult { success: true, message: "copied".into(), select: None, clear_clipboard: None }).unwrap();
        app.poll_events(&ctx);
        assert_eq!(app.operations, 0);
        while app.panes[1].active_tab().loading {
            let event = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(event, &ctx);
        }
        assert!(app.panes[1].active_tab().entries.iter().any(|entry| entry.path == copied));
    }

    #[test]
    fn new_folder_dialog_preserves_korean_ime_composition() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let mut session = winfinder_core::Session::default();
        session.panes[0].tabs[0].history = History::new(directory.path().to_owned());
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        let frame = |app: &mut WinFinderApp, events| {
            let output = ctx.run_pass(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    app.handle_shortcuts(ctx);
                    app.dialog_window(ctx);
                },
            );
            let ime = output.platform_output.ime;
            output.drop_without_applying_deltas();
            let name = match &app.dialog {
                Some(Dialog::NewFolder { name, .. }) => name.clone(),
                _ => panic!("the new-folder dialog should remain open"),
            };
            (name, ime)
        };

        // Reopening the dialog must initialize focus again without interrupting later frames.
        for _ in 0..2 {
            frame(
                &mut app,
                vec![egui::Event::Key {
                    key: Key::N,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::CTRL | Modifiers::COMMAND,
                }],
            );
            let (_, ime) = frame(&mut app, vec![]);
            assert!(!ime.unwrap().should_interrupt_composition);
            for text in ["ㅎ", "하", "한"] {
                let (name, ime) = frame(
                    &mut app,
                    vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                        text: text.into(),
                        active_range_chars: None,
                    })],
                );
                assert_eq!(name, format!("새 폴더{text}"));
                assert!(!ime.unwrap().should_interrupt_composition);
            }
            let (name, ime) = frame(
                &mut app,
                vec![egui::Event::Ime(egui::ImeEvent::Commit("한".into()))],
            );
            assert_eq!(name, "새 폴더한");
            assert!(!ime.unwrap().should_interrupt_composition);
            // Close without creating a folder, then exercise the shortcut again.
            ctx.run_pass(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key: Key::Escape,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ctx| app.dialog_window(ctx),
            )
            .drop_without_applying_deltas();
            assert!(app.dialog.is_none());
            ctx.run_pass(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
        }
    }

    #[test]
    fn requested_behaviors_rename_and_launch_cursor() {
        let ctx = egui::Context::default();
        let mut app = WinFinderApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), Default::default(), true);
        for _ in 0..2 {
            app.start_rename_path(PathBuf::from("example.txt"));
            ctx.run_pass(egui::RawInput::default(), |ctx| app.dialog_window(ctx)).drop_without_applying_deltas();
            ctx.run_pass(egui::RawInput { events: vec![egui::Event::Text("X".into())], ..Default::default() }, |ctx| app.dialog_window(ctx)).drop_without_applying_deltas();
            assert!(matches!(&app.dialog, Some(Dialog::Rename { name, .. }) if name == "example.txtX"));
        }
        let (tx, rx) = channel();
        app.launches.push((Instant::now() - Duration::from_secs(1), rx));
        let output = ctx.run_pass(egui::RawInput::default(), |ctx| app.update_launch_cursor(ctx));
        assert_eq!(output.platform_output.cursor_icon, egui::CursorIcon::Progress);
        output.drop_without_applying_deltas();
        tx.send(Ok(())).unwrap();
        ctx.run_pass(egui::RawInput::default(), |ctx| app.update_launch_cursor(ctx)).drop_without_applying_deltas();
        assert!(app.launches.is_empty());
    }

    #[test]
    fn refresh_tracks_pending_downloads_in_visible_panes_until_the_check_is_shown() {
        let ctx = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let mut session = winfinder_core::Session {
            preset: LayoutPreset::OneByTwo,
            ..Default::default()
        };
        for pane in &mut session.panes {
            pane.tabs[0].history = History::new(directory.path().to_owned());
        }
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        for _ in 0..app.panes.len() {
            let loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            app.apply_load_event(loaded, &ctx);
        }

        let mut file = parent_entry(&directory.path().join("one-drive.txt"));
        file.is_dir = false;
        file.attributes = 0x0008_0000;
        file.one_drive = Some(OneDriveStatus::NotInSync);
        app.panes[1].active_tab_mut().apply_entries(vec![file.clone()]);
        app.panes[2].active_tab_mut().apply_entries(vec![file.clone()]);
        assert_eq!(one_drive_visual(OneDriveStatus::NotInSync).0, "↻");

        let refresh = |app: &mut WinFinderApp| {
            app.last_auto_refresh = Instant::now() - AUTO_REFRESH;
            ctx.run_pass(egui::RawInput::default(), |ctx| app.refresh_visible_panes(ctx))
                .drop_without_applying_deltas();
        };
        refresh(&mut app);
        assert!(app.panes[0].active_tab().loading);
        assert!(app.panes[1].active_tab().loading);
        assert!(!app.panes[2].active_tab().loading);
        let pending_tab = app.panes[1].active_tab().id;
        file.one_drive = Some(OneDriveStatus::AlwaysAvailable);
        for _ in 0..2 {
            let mut loaded = app.load_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if loaded.tab_id == pending_tab {
                loaded.result = Ok(vec![file.clone()]);
            }
            app.apply_load_event(loaded, &ctx);
        }
        assert!(!app.panes[1].active_tab().one_drive_download_pending);
        assert_eq!(
            one_drive_visual(app.panes[1].active_tab().entries[0].one_drive.unwrap()).0,
            "✓"
        );
        refresh(&mut app);
        assert!(app.panes[0].active_tab().loading);
        assert!(!app.panes[1].active_tab().loading);
        assert!(!app.panes[2].active_tab().loading);

        ctx.run_pass(
            egui::RawInput {
                events: vec![egui::Event::WindowFocused(true)],
                ..Default::default()
            },
            |ctx| app.refresh_visible_panes(ctx),
        )
        .drop_without_applying_deltas();
        assert!(app.panes[1].active_tab().loading);
        assert!(!app.panes[2].active_tab().loading);
    }

    #[test]
    fn ctrl_digits_focus_visible_panes_even_when_numpad_reports_an_arrow() {
        let ctx = egui::Context::default();
        let editor = egui::Id::unique("pane-editor");
        let session = winfinder_core::Session {
            preset: LayoutPreset::TwoByTwo,
            ..Default::default()
        };
        let mut app = WinFinderApp::new(
            &eframe::CreationContext::_new_kittest(ctx.clone()),
            session,
            true,
        );
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        let press = |app: &mut WinFinderApp, key, physical_key, modifiers, text_focused| {
            ctx.run_pass(
                egui::RawInput {
                    events: vec![egui::Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    ..Default::default()
                },
                |ctx| {
                    if text_focused {
                        ctx.memory_mut(|memory| memory.request_focus(editor));
                        assert!(ctx.egui_wants_keyboard_input());
                    }
                    app.handle_shortcuts(ctx);
                    if text_focused {
                        assert!(!ctx.egui_wants_keyboard_input());
                    }
                },
            )
            .drop_without_applying_deltas();
        };

        for (index, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4]
            .into_iter()
            .enumerate()
        {
            press(&mut app, key, None, ctrl, false);
            assert_eq!(app.active_pane, index);
        }
        press(&mut app, Key::Num3, None, ctrl, false);
        press(&mut app, Key::ArrowLeft, Some(Key::Num4), ctrl, true);
        assert_eq!(app.active_pane, 3);
        press(&mut app, Key::Num1, None, ctrl | Modifiers::SHIFT, false);
        assert_eq!(app.active_pane, 3);
        app.preset = LayoutPreset::OneByTwo;
        app.active_pane = 0;
        press(&mut app, Key::Num4, None, ctrl, false);
        assert_eq!(app.active_pane, 0);
    }

    #[test]
    fn tab_shortcuts_accept_ctrl_arrows_and_preserve_existing_bindings() {
        let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
        for (key, modifiers, expected) in [
            (Key::ArrowLeft, ctrl, (true, false)),
            (Key::ArrowRight, ctrl, (false, true)),
            (Key::ArrowLeft, Modifiers::ALT, (false, false)),
            (Key::ArrowRight, Modifiers::NONE, (false, false)),
            (Key::ArrowRight, ctrl | Modifiers::ALT, (false, false)),
            (Key::ArrowLeft, ctrl | Modifiers::SHIFT, (false, false)),
            (Key::Tab, ctrl, (false, true)),
            (Key::Tab, ctrl | Modifiers::SHIFT, (true, false)),
        ] {
            let ctx = egui::Context::default();
            let raw = egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                assert_eq!(ui.input_mut(consume_tab_shortcuts), expected);
            })
            .drop_without_applying_deltas();
        }
    }

    #[test]
    fn keyboard_selection_scrolls_only_at_view_edges() {
        let row_pitch = ROW_HEIGHT + 4.0;
        let viewport = row_pitch * 10.0;

        assert_eq!(scroll_to_show_row(4, 0.0, viewport, row_pitch), 0.0);
        assert_eq!(scroll_to_show_row(9, 0.0, viewport, row_pitch), 0.0);
        assert_eq!(scroll_to_show_row(10, 0.0, viewport, row_pitch), row_pitch);
        assert_eq!(scroll_to_show_row(9, 5.0, viewport, row_pitch), 5.0);
        assert_eq!(
            scroll_to_show_row(20, 5.0, viewport, row_pitch),
            row_pitch * 11.0
        );
        assert_eq!(scroll_to_show_row(0, 5.0, viewport, row_pitch), 0.0);
    }

    #[test]
    fn split_axis_clamps_to_minimum_pane_size() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));
        let (columns, handle) = split_axis(rect, 2, PANE_GAP, 0.0, MIN_PANE_WIDTH, true);
        assert_eq!(columns[0].width(), MIN_PANE_WIDTH);
        assert_eq!(handle.unwrap().width(), PANE_GAP);

        let (rows, _) = split_axis(rect, 2, PANE_GAP, 1.0, MIN_PANE_HEIGHT, false);
        assert_eq!(rows[1].height(), MIN_PANE_HEIGHT);
    }
}
