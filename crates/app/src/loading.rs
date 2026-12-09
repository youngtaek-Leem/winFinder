use eframe::egui::{self, Align2, Rect, Sense, Ui, pos2, vec2};
use std::time::Duration;

pub fn loading_bar(ui: &mut Ui, status: Option<(&str, Option<f32>)>) {
    let (bounds, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let Some((label, progress)) = status else {
        return;
    };
    response.widget_info(|| {
        let mut info =
            egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, ui.is_enabled(), label);
        info.value = progress.map(|fraction| f64::from(fraction) * 100.0);
        info
    });
    let track = Rect::from_min_max(
        pos2(bounds.left(), bounds.bottom() - 8.0),
        pos2(bounds.right(), bounds.bottom() - 3.0),
    );
    let (start, end) = if let Some(fraction) = progress {
        (0.0, fraction.clamp(0.0, 1.0))
    } else {
        let time = ui.input(|input| input.time);
        let start = (time * 0.8).rem_euclid(1.25) as f32 - 0.25;
        ui.ctx().request_repaint_after(Duration::from_millis(16));
        (start.max(0.0), (start + 0.25).min(1.0))
    };
    ui.painter().text(
        bounds.left_top(),
        Align2::LEFT_TOP,
        label,
        egui::TextStyle::Body.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    ui.painter()
        .rect_filled(track, 2.0, ui.visuals().widgets.inactive.bg_fill);
    let segment = Rect::from_x_y_ranges(
        (track.left() + track.width() * start)..=(track.left() + track.width() * end),
        track.y_range(),
    );
    ui.painter()
        .rect_filled(segment, 2.0, ui.visuals().selection.stroke.color);
}
