mod data;

use data::{Envelope, Info, Range, WaveFile};
use eframe::egui::{self, Align2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

const MIN_SPAN: f64 = 0.001;
const MIN_AMPLITUDE: f32 = 1.0 / 1024.0;
const MAX_AMPLITUDE: f32 = 16.0;
const AXIS_GUTTER: f32 = 66.0;

#[derive(Default)]
pub(crate) struct WavPreview {
    worker: Option<Worker>,
    file: Option<FileView>,
    scale: Scale,
}

#[derive(Clone, Copy)]
struct Scale {
    seconds: Option<f64>,
    amplitude: f32,
}

impl Default for Scale {
    fn default() -> Self {
        Self {
            seconds: None,
            amplitude: 1.0,
        }
    }
}

struct FileView {
    id: u64,
    start: f64,
    info: Option<Info>,
    error: Option<String>,
    requested: Option<Range>,
    envelope: Option<Envelope>,
}

impl WavPreview {
    pub fn open(&mut self, path: PathBuf, ctx: &egui::Context) {
        let worker = self.worker.get_or_insert_with(|| Worker::new(ctx.clone()));
        self.file = Some(FileView {
            id: worker.submit(Command::Open(path)),
            start: 0.0,
            info: None,
            error: None,
            requested: None,
            envelope: None,
        });
    }

    pub fn clear_file(&mut self) {
        if self.file.take().is_some()
            && let Some(worker) = &self.worker
        {
            worker.submit(Command::Close);
        }
    }

    pub fn reset_scale(&mut self) {
        self.scale = Scale::default();
    }

    pub fn active(&self) -> bool {
        self.file.is_some()
    }

    pub fn poll(&mut self) {
        let (Some(file), Some(worker)) = (&mut self.file, &self.worker) else {
            return;
        };
        while let Ok((revision, update)) = worker.results.try_recv() {
            if revision != worker.revision.load(Ordering::Relaxed) {
                continue;
            }
            match update {
                Ok(Update::Opened(info)) => {
                    file.info = Some(info);
                    self.scale
                        .seconds
                        .get_or_insert(info.duration().max(MIN_SPAN));
                }
                Ok(Update::Samples(envelope)) => file.envelope = Some(envelope),
                Err(error) => file.error = Some(error),
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let (Some(file), Some(worker)) = (&mut self.file, &self.worker) else {
            return;
        };
        if let Some(error) = &file.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("WAV 파형을 표시할 수 없습니다. {error}"),
            );
            return;
        }
        let Some(info) = file.info else {
            crate::loading::loading_bar(ui, Some(("WAV 파형 준비 중…", None)));
            return;
        };

        let duration = info.duration();
        let span = self.scale.seconds.unwrap_or(duration.max(MIN_SPAN));
        let mut axes = Axes {
            start: file.start,
            span,
            amplitude: self.scale.amplitude,
        };
        axes.controls(ui, duration);
        ui.horizontal(|ui| {
            ui.label(format!(
                "{} Hz · {}채널 · {:.3}초",
                info.sample_rate, info.channels, duration
            ));
            if file.envelope.is_none() {
                ui.spinner().on_hover_text("파형 읽는 중");
            }
        });

        let row_spacing = ui.spacing().item_spacing.y;
        let height = (ui.available_height() - 25.0).max(40.0);
        let track_height = ((height + row_spacing) / info.channels as f32 - row_spacing).max(95.0);
        let mut plot_x = None;
        let mut drag_dx = 0.0;
        egui::ScrollArea::vertical()
            .id_salt(("wav-channels", file.id))
            .max_height(height)
            .auto_shrink([false, true])
            .scroll_source(egui::scroll_area::ScrollSource {
                drag: egui::scroll_area::DragScroll::Never,
                ..Default::default()
            })
            .show_rows(ui, track_height, info.channels, |ui, rows| {
                let width = ui.available_width();
                for channel in rows {
                    let (track, response) =
                        ui.allocate_exact_size(vec2(width, track_height), Sense::hover());
                    let plot = Rect::from_min_max(
                        pos2(
                            (track.left() + AXIS_GUTTER).min(track.right() - 1.0),
                            track.top() + 6.0,
                        ),
                        pos2(track.right(), track.bottom() - 6.0),
                    );
                    plot_x = Some(plot.x_range());
                    let envelope = file
                        .envelope
                        .as_ref()
                        .filter(|_| axes.start == file.start && axes.span == span);
                    draw_track(ui, plot, axes, envelope, channel, info.channels);
                    if duration > axes.span {
                        let drag = ui.interact(plot, response.id.with("wave-pan"), Sense::drag());
                        drag_dx += drag.drag_delta().x;
                        let icon = if drag.dragged() {
                            egui::CursorIcon::Grabbing
                        } else {
                            egui::CursorIcon::Grab
                        };
                        drag.on_hover_cursor(icon);
                    }
                }
            });
        let Some(plot_x) = plot_x else {
            return;
        };
        let width = plot_x.span();
        draw_time_axis(ui, plot_x, axes);

        axes.start = (axes.start - f64::from(drag_dx / width) * axes.span)
            .clamp(0.0, (duration - axes.span).max(0.0));
        if drag_dx != 0.0 {
            ui.ctx().request_repaint();
        }
        file.start = axes.start;
        self.scale = Scale {
            seconds: Some(axes.span),
            amplitude: axes.amplitude,
        };

        let pixels = (width * ui.ctx().pixels_per_point()).ceil() as usize;
        let range = Range::new(info, axes.start, axes.span, pixels);
        if file.requested != Some(range) {
            file.requested = Some(range);
            file.envelope = None;
            worker.submit(Command::Read(range));
            ui.ctx().request_repaint();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_axes(&self) -> Option<(f64, f32, f64, f64)> {
        let file = self.file.as_ref()?;
        Some((
            self.scale.seconds?,
            self.scale.amplitude,
            file.start,
            file.info?.duration(),
        ))
    }

    #[cfg(test)]
    pub(crate) fn set_test_scale(&mut self, seconds: f64, amplitude: f32) {
        self.scale = Scale {
            seconds: Some(seconds),
            amplitude,
        };
    }
}

#[derive(Clone, Copy)]
struct Axes {
    start: f64,
    span: f64,
    amplitude: f32,
}

impl Axes {
    fn controls(&mut self, ui: &mut Ui, duration: f64) {
        let full_span = duration.max(MIN_SPAN);
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("X  {:.*}초", time_decimals(self.span), self.span));
            if ui
                .add_enabled(self.span < full_span, egui::Button::new("−"))
                .on_hover_text("X축 축소")
                .clicked()
            {
                self.zoom_time(2.0, full_span);
            }
            if ui
                .add_enabled(self.span > MIN_SPAN, egui::Button::new("+"))
                .on_hover_text("X축 확대")
                .clicked()
            {
                self.zoom_time(0.5, full_span);
            }
            ui.separator();
            ui.label(format!("Y  ±{:.3}", self.amplitude));
            if ui
                .add_enabled(self.amplitude < MAX_AMPLITUDE, egui::Button::new("−"))
                .on_hover_text("Y축 축소")
                .clicked()
            {
                self.zoom_amplitude(2.0);
            }
            if ui
                .add_enabled(self.amplitude > MIN_AMPLITUDE, egui::Button::new("+"))
                .on_hover_text("Y축 확대")
                .clicked()
            {
                self.zoom_amplitude(0.5);
            }
            if ui.button("전체 보기").clicked() {
                *self = Self {
                    start: 0.0,
                    span: full_span,
                    amplitude: 1.0,
                };
            }
        });
    }

    fn zoom_time(&mut self, factor: f64, full_span: f64) {
        let span = (self.span * factor).clamp(MIN_SPAN, full_span.max(self.span));
        self.start =
            (self.start + (self.span - span) * 0.5).clamp(0.0, (full_span - span).max(0.0));
        self.span = span;
    }

    fn zoom_amplitude(&mut self, factor: f32) {
        self.amplitude = (self.amplitude * factor).clamp(MIN_AMPLITUDE, MAX_AMPLITUDE);
    }
}

fn time_decimals(span: f64) -> usize {
    ((-(span / 4.0).log10()).ceil() as usize + 1).min(6)
}

fn tick_count(width: f32) -> usize {
    ((width / 105.0) as usize).clamp(1, 4)
}

fn draw_time_axis(ui: &mut Ui, x_range: egui::Rangef, axes: Axes) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let count = tick_count(x_range.span());
    for tick in 0..=count {
        let fraction = tick as f64 / count as f64;
        let align = if tick == 0 {
            Align2::LEFT_TOP
        } else if tick == count {
            Align2::RIGHT_TOP
        } else {
            Align2::CENTER_TOP
        };
        ui.painter().text(
            pos2(x_range.min + x_range.span() * fraction as f32, rect.top()),
            align,
            format!(
                "{:.*}s",
                time_decimals(axes.span),
                axes.start + axes.span * fraction
            ),
            egui::TextStyle::Small.resolve(ui.style()),
            ui.visuals().text_color(),
        );
    }
}

fn draw_track(
    ui: &Ui,
    plot: Rect,
    axes: Axes,
    envelope: Option<&Envelope>,
    channel: usize,
    channels: usize,
) {
    let painter = ui.painter();
    painter.rect_filled(plot, 2.0, ui.visuals().faint_bg_color);
    let axis = ui.visuals().widgets.noninteractive.bg_stroke;
    let paint = painter.with_clip_rect(plot);
    paint.hline(plot.x_range(), plot.center().y, axis);
    let count = tick_count(plot.width());
    for tick in 1..count {
        let x = plot.left() + plot.width() * tick as f32 / count as f32;
        paint.vline(x, plot.y_range(), axis);
    }
    let font = egui::TextStyle::Small.resolve(ui.style());
    let text = ui.visuals().text_color();
    painter.text(
        pos2(plot.left() - 6.0, plot.top()),
        Align2::RIGHT_TOP,
        format!("+{:.3}", axes.amplitude),
        font.clone(),
        text,
    );
    painter.text(
        pos2(plot.left() - 6.0, plot.center().y),
        Align2::RIGHT_CENTER,
        format!("CH {}", channel + 1),
        font.clone(),
        text,
    );
    painter.text(
        pos2(plot.left() - 6.0, plot.bottom()),
        Align2::RIGHT_BOTTOM,
        format!("−{:.3}", axes.amplitude),
        font,
        text,
    );

    let Some(envelope) = envelope else {
        return;
    };
    let stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);
    let y = |value: f32| {
        plot.center().y - (value / axes.amplitude).clamp(-1.0, 1.0) * plot.height() * 0.5
    };
    let mut previous = None;
    for (&time, column) in envelope
        .seconds
        .iter()
        .zip(envelope.peaks.chunks_exact(channels))
    {
        let peak = column[channel];
        if peak.min > peak.max {
            previous = None;
            continue;
        }
        let x = plot.left() + plot.width() * ((time - axes.start) / axes.span) as f32;
        let top = pos2(x, y(peak.max));
        if envelope.individual_samples
            && let Some(last) = previous
        {
            paint.line_segment([last, top], stroke);
        }
        if envelope.individual_samples || peak.min == peak.max {
            paint.circle_filled(top, stroke.width * 0.75, stroke.color);
        } else {
            paint.line_segment([top, pos2(x, y(peak.min))], stroke);
        }
        previous = Some(top);
    }
}

enum Command {
    Open(PathBuf),
    Read(Range),
    Close,
}

enum Update {
    Opened(Info),
    Samples(Envelope),
}

struct Worker {
    requests: Sender<(u64, Command)>,
    results: Receiver<(u64, Result<Update, String>)>,
    revision: Arc<AtomicU64>,
}

impl Worker {
    fn new(ctx: egui::Context) -> Self {
        let (requests, incoming) = channel();
        let (outgoing, results) = channel();
        let revision = Arc::new(AtomicU64::new(0));
        let latest = revision.clone();
        std::thread::spawn(move || {
            let mut wave = None;
            while let Ok(mut request) = incoming.recv() {
                while let Ok(newer) = incoming.try_recv() {
                    request = newer;
                }
                let (id, command) = request;
                let current = || id == latest.load(Ordering::Relaxed);
                if !current() {
                    continue;
                }
                let update = match command {
                    Command::Open(path) => {
                        wave = None;
                        WaveFile::open(&path).map(|reader| {
                            let info = reader.info;
                            wave = Some(reader);
                            Some(Update::Opened(info))
                        })
                    }
                    Command::Read(range) => match &mut wave {
                        Some(reader) => reader
                            .envelope(range, current)
                            .map(|samples| samples.map(Update::Samples)),
                        None => continue,
                    },
                    Command::Close => {
                        wave = None;
                        continue;
                    }
                };
                let update = match update {
                    Ok(Some(update)) => Ok(update),
                    Ok(None) => continue,
                    Err(error) => Err(error.to_string()),
                };
                if current() {
                    if outgoing.send((id, update)).is_err() {
                        break;
                    }
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            }
        });
        Self {
            requests,
            results,
            revision,
        }
    }

    fn submit(&self, command: Command) -> u64 {
        let id = self
            .revision
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let _ = self.requests.send((id, command));
        id
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_and_amplitude_zoom_are_independent() {
        let mut axes = Axes {
            start: 2.0,
            span: 4.0,
            amplitude: 1.0,
        };
        axes.zoom_time(0.5, 16.0);
        assert_eq!((axes.start, axes.span, axes.amplitude), (3.0, 2.0, 1.0));
        axes.zoom_amplitude(0.5);
        assert_eq!((axes.start, axes.span, axes.amplitude), (3.0, 2.0, 0.5));
        axes.zoom_time(2.0, 16.0);
        assert_eq!((axes.start, axes.span, axes.amplitude), (2.0, 4.0, 0.5));
        axes.zoom_amplitude(2.0);
        assert_eq!((axes.start, axes.span, axes.amplitude), (2.0, 4.0, 1.0));
    }
}
