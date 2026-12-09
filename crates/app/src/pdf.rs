use crate::loading::loading_bar;
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, TextureHandle, TextureOptions, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use winfinder_preview::{PdfSession, Preview};

const CACHE_LIMIT: usize = 96 * 1024 * 1024;
const GAP: f32 = 12.0;

enum Command {
    Open(u64, PathBuf),
    Render(u64, usize),
    Close,
}
enum Event {
    PageInfo(u64, usize, usize),
    Opened(u64, Result<Vec<(f32, f32)>, String>),
    Rendered(u64, usize, Result<Preview, String>),
}

pub struct PdfViewer {
    tx: Sender<Command>,
    rx: Receiver<Event>,
    generation: Option<u64>,
    page_info: Option<(usize, usize)>,
    sizes: Option<Vec<(f32, f32)>>,
    cache: HashMap<usize, CachedPage>,
    seen: HashSet<usize>,
    failed: HashMap<usize, String>,
    bytes: usize,
    clock: u64,
    visible: Vec<usize>,
    in_flight: bool,
    background: usize,
    error: Option<String>,
}
struct CachedPage {
    texture: TextureHandle,
    bytes: usize,
    used: u64,
}

impl PdfViewer {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut session: Option<(u64, PdfSession)> = None;
            let mut pending = None;
            while let Some(command) = pending.take().or_else(|| commands.recv().ok()) {
                match command {
                    Command::Close => session = None,
                    Command::Open(generation, path) => {
                        session = None;
                        let result = PdfSession::open(&path).and_then(|pdf| {
                            let count = pdf.page_count();
                            let mut sizes = Vec::with_capacity(count);
                            if events.send(Event::PageInfo(generation, 0, count)).is_err() {
                                return Err(String::new());
                            }
                            ctx.request_repaint();
                            let mut last_report = Instant::now();
                            for index in 0..count {
                                if let Ok(next) = commands.try_recv() {
                                    pending = Some(next);
                                    return Err(String::new());
                                }
                                sizes.push(pdf.page_size(index)?);
                                if last_report.elapsed() >= Duration::from_millis(100) {
                                    if events
                                        .send(Event::PageInfo(generation, sizes.len(), count))
                                        .is_err()
                                    {
                                        return Err(String::new());
                                    }
                                    last_report = Instant::now();
                                    ctx.request_repaint();
                                }
                            }
                            session = Some((generation, pdf));
                            Ok(sizes)
                        });
                        if pending.is_none() {
                            if events.send(Event::Opened(generation, result)).is_err() {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                    Command::Render(generation, page) => {
                        if let Some((current, pdf)) = &session
                            && *current == generation
                        {
                            let result = pdf.render_page(page);
                            if events
                                .send(Event::Rendered(generation, page, result))
                                .is_err()
                            {
                                break;
                            }
                            ctx.request_repaint();
                        }
                    }
                }
            }
        });
        Self {
            tx,
            rx,
            generation: None,
            page_info: None,
            sizes: None,
            cache: HashMap::new(),
            seen: HashSet::new(),
            failed: HashMap::new(),
            bytes: 0,
            clock: 0,
            visible: Vec::new(),
            in_flight: false,
            background: 0,
            error: None,
        }
    }

    pub fn open(&mut self, generation: u64, path: PathBuf) {
        self.reset();
        self.generation = Some(generation);
        let _ = self.tx.send(Command::Open(generation, path));
    }
    pub fn close(&mut self) {
        self.reset();
        let _ = self.tx.send(Command::Close);
    }
    fn reset(&mut self) {
        self.generation = None;
        self.page_info = None;
        self.sizes = None;
        self.cache.clear();
        self.seen.clear();
        self.failed.clear();
        self.bytes = 0;
        self.clock = 0;
        self.visible.clear();
        self.in_flight = false;
        self.background = 0;
        self.error = None;
    }
    pub fn active(&self) -> bool {
        self.generation.is_some()
    }
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::PageInfo(generation, done, total) if self.generation == Some(generation) => {
                    self.page_info = Some((done, total));
                }
                Event::Opened(generation, result) if self.generation == Some(generation) => {
                    self.page_info = None;
                    match result {
                        Ok(sizes) => self.sizes = Some(sizes),
                        Err(error) => self.error = Some(error),
                    }
                }
                Event::Rendered(generation, page, result)
                    if self.generation == Some(generation) =>
                {
                    self.in_flight = false;
                    self.seen.insert(page);
                    match result {
                        Ok(Preview::Pdf {
                            rgba,
                            width,
                            height,
                            ..
                        }) => {
                            let bytes = rgba.len();
                            let image = egui::ColorImage::from_rgba_unmultiplied(
                                [width as usize, height as usize],
                                &rgba,
                            );
                            let texture = ctx.load_texture(
                                format!("pdf:{generation}:{page}"),
                                image,
                                TextureOptions::LINEAR,
                            );
                            self.clock += 1;
                            if let Some(old) = self.cache.insert(
                                page,
                                CachedPage {
                                    texture,
                                    bytes,
                                    used: self.clock,
                                },
                            ) {
                                self.bytes -= old.bytes;
                            }
                            self.bytes += bytes;
                            self.trim_cache();
                        }
                        Ok(_) => {
                            self.failed
                                .insert(page, "잘못된 PDF 렌더링 결과".to_string());
                        }
                        Err(error) => {
                            self.failed.insert(page, error);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    fn trim_cache(&mut self) {
        while self.bytes > CACHE_LIMIT && self.cache.len() > 1 {
            let candidate = self
                .cache
                .iter()
                .filter(|(page, _)| !self.visible.contains(page))
                .min_by_key(|(_, page)| page.used)
                .map(|(&index, _)| index)
                .or_else(|| {
                    self.cache
                        .iter()
                        .min_by_key(|(_, page)| page.used)
                        .map(|(&index, _)| index)
                });
            if let Some(page) = candidate.and_then(|index| self.cache.remove(&index)) {
                self.bytes -= page.bytes;
            } else {
                break;
            }
        }
    }
    pub fn schedule(&mut self) {
        if self.in_flight || self.error.is_some() {
            return;
        }
        let (Some(generation), Some(sizes)) = (self.generation, &self.sizes) else {
            return;
        };
        let count = sizes.len();
        let visible = self
            .visible
            .iter()
            .copied()
            .find(|p| !self.cache.contains_key(p) && !self.failed.contains_key(p));
        let adjacent = self
            .visible
            .first()
            .and_then(|first| first.checked_sub(1))
            .into_iter()
            .chain(
                self.visible
                    .last()
                    .map(|last| last + 1)
                    .filter(|p| *p < count),
            )
            .find(|p| !self.seen.contains(p));
        while self.background < count && self.seen.contains(&self.background) {
            self.background += 1;
        }
        let page = visible
            .or(adjacent)
            .or((self.background < count).then_some(self.background));
        if let Some(page) = page
            && self.tx.send(Command::Render(generation, page)).is_ok()
        {
            self.in_flight = true;
        }
    }
    pub fn show(&mut self, ui: &mut egui::Ui, zoom: f32) {
        if let Some(error) = &self.error {
            ui.colored_label(Color32::LIGHT_RED, error);
            return;
        }
        let Some(sizes) = &self.sizes else {
            if let Some((done, total)) = self.page_info {
                let label = format!("PDF 페이지 정보 {done} / {total}");
                loading_bar(ui, Some((&label, Some(done as f32 / total.max(1) as f32))));
            } else {
                loading_bar(ui, Some(("PDF 파일 여는 중…", None)));
            }
            return;
        };
        if self.seen.is_empty() {
            loading_bar(ui, Some(("PDF 첫 화면 렌더링 중…", None)));
        }
        let count = sizes.len();
        let page_width = (ui.available_width() - 24.0).max(50.0) * zoom / 1.5;
        let mut offsets = Vec::with_capacity(count + 1);
        offsets.push(0.0f32);
        for (width, height) in sizes {
            offsets.push(offsets.last().copied().unwrap() + page_width * height / width + GAP);
        }
        let current = self.visible.first().copied().unwrap_or(0);
        ui.label(format!("{} / {} 페이지", current + 1, count));
        let mut visible = Vec::new();
        egui::ScrollArea::both()
            .id_salt(("pdf-scroll", self.generation))
            .show_viewport(ui, |ui, viewport| {
                ui.set_min_size(Vec2::new(page_width, offsets[count]));
                let first = offsets
                    .partition_point(|y| *y <= viewport.min.y)
                    .saturating_sub(1)
                    .min(count - 1);
                let end = offsets.partition_point(|y| *y < viewport.max.y).min(count);
                for page in first..end.max(first + 1) {
                    visible.push(page);
                    let top = ui.min_rect().top() + offsets[page];
                    let height = offsets[page + 1] - offsets[page] - GAP;
                    let rect = Rect::from_min_size(
                        Pos2::new(ui.min_rect().left(), top),
                        Vec2::new(page_width, height),
                    );
                    if let Some(cached) = self.cache.get_mut(&page) {
                        self.clock += 1;
                        cached.used = self.clock;
                        ui.painter().image(
                            cached.texture.id(),
                            rect,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.painter().rect_filled(rect, 0.0, Color32::from_gray(65));
                        let label = self
                            .failed
                            .get(&page)
                            .map(|e| format!("페이지 {}: {e}", page + 1))
                            .unwrap_or_else(|| format!("페이지 {} 로딩 중...", page + 1));
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            label,
                            FontId::proportional(14.0),
                            Color32::WHITE,
                        );
                    }
                }
                ui.allocate_rect(
                    Rect::from_min_size(ui.min_rect().min, Vec2::new(page_width, offsets[count])),
                    Sense::hover(),
                );
            });
        if self.visible != visible {
            ui.ctx().request_repaint();
        }
        self.visible = visible;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolling_prioritizes_visible_pages_and_ignores_stale_results() {
        let (tx, commands) = mpsc::channel();
        let (events, rx) = mpsc::channel();
        let mut viewer = PdfViewer {
            tx,
            rx,
            generation: Some(7),
            page_info: None,
            sizes: Some(vec![(100.0, 100.0); 100]),
            cache: HashMap::new(),
            seen: HashSet::new(),
            failed: HashMap::new(),
            bytes: 0,
            clock: 0,
            visible: vec![0],
            in_flight: false,
            background: 0,
            error: None,
        };
        viewer.schedule();
        assert!(matches!(commands.try_recv(), Ok(Command::Render(7, 0))));
        viewer.visible = vec![80];
        events.send(Event::PageInfo(7, 25, 100)).unwrap();
        events.send(Event::PageInfo(6, 40, 100)).unwrap();
        events
            .send(Event::Rendered(6, 0, Err("stale".into())))
            .unwrap();
        viewer.poll(&egui::Context::default());
        assert!(viewer.in_flight);
        assert_eq!(viewer.page_info, Some((25, 100)));
        events
            .send(Event::Rendered(7, 0, Err("failed".into())))
            .unwrap();
        viewer.poll(&egui::Context::default());
        viewer.schedule();
        assert!(matches!(commands.try_recv(), Ok(Command::Render(7, 80))));
        events
            .send(Event::Rendered(7, 80, Err("failed".into())))
            .unwrap();
        viewer.poll(&egui::Context::default());
        viewer.schedule();
        assert!(matches!(commands.try_recv(), Ok(Command::Render(7, 79))));
    }

    #[test]
    fn background_skips_pages_already_processed() {
        let (tx, commands) = mpsc::channel();
        let (_events, rx) = mpsc::channel();
        let mut viewer = PdfViewer {
            tx,
            rx,
            generation: Some(1),
            page_info: None,
            sizes: Some(vec![(100.0, 100.0); 5]),
            cache: HashMap::new(),
            seen: HashSet::from([0, 1, 2]),
            failed: HashMap::from([(0, "x".into())]),
            bytes: 0,
            clock: 0,
            visible: vec![0],
            in_flight: false,
            background: 0,
            error: None,
        };
        viewer.schedule();
        assert!(matches!(commands.try_recv(), Ok(Command::Render(1, 3))));
    }
    #[test]
    fn wheel_scroll_moves_between_pages() {
        let ctx = egui::Context::default();
        let mut viewer = PdfViewer::new(ctx.clone());
        viewer.generation = Some(99);
        viewer.sizes = Some(vec![(300.0, 400.0); 12]);
        let frame = |viewer: &mut PdfViewer, events| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 400.0))),
                events,
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| viewer.show(ui, 1.5));
            })
            .drop_without_applying_deltas();
        };
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(Pos2::new(200.0, 200.0))],
        );
        assert_eq!(viewer.visible.first(), Some(&0));
        frame(
            &mut viewer,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -900.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        for _ in 0..30 {
            frame(&mut viewer, vec![]);
        }
        assert!(viewer.visible[0] > 0, "visible pages: {:?}", viewer.visible);
    }
}
