use eframe::egui::{self, Key};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Previous,
    Next,
}

pub(crate) fn adjacent_file(
    current: usize,
    row_count: usize,
    steps: &[Direction],
    is_file: impl Fn(usize) -> bool,
) -> Option<usize> {
    let mut selected = current;
    for step in steps {
        let next = match step {
            Direction::Previous => (0..selected).rev().find(|&row| is_file(row)),
            Direction::Next => (selected + 1..row_count).find(|&row| is_file(row)),
        };
        if let Some(next) = next {
            selected = next;
        }
    }
    (selected != current).then_some(selected)
}

pub(crate) fn take_arrow_keys(ctx: &egui::Context, steps: &mut Vec<Direction>) {
    if ctx.text_edit_focused() {
        steps.clear();
        return;
    }
    ctx.input_mut(|input| {
        input.events.retain(|event| match event {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_none() => {
                let step = match key {
                    Key::ArrowUp => Direction::Previous,
                    Key::ArrowDown => Direction::Next,
                    _ => return true,
                };
                steps.push(step);
                false
            }
            _ => true,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_skips_folders_and_stops_at_both_ends_in_event_order() {
        let files = [false, true, false, true, false, true, false];
        let adjacent =
            |index, steps: &[Direction]| adjacent_file(index, files.len(), steps, |row| files[row]);
        assert_eq!(adjacent(1, &[Direction::Previous]), None);
        assert_eq!(adjacent(5, &[Direction::Next]), None);
        assert_eq!(adjacent(3, &[Direction::Previous]), Some(1));
        assert_eq!(adjacent(3, &[Direction::Next]), Some(5));
        assert_eq!(
            adjacent(1, &[Direction::Previous, Direction::Next]),
            Some(3)
        );
    }

    #[test]
    fn preview_navigation_leaves_modified_keys_and_text_edit_arrows_to_their_widgets() {
        let ctx = egui::Context::default();
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let events = || {
            vec![
                key(Key::ArrowUp, egui::Modifiers::NONE),
                key(Key::ArrowDown, egui::Modifiers::SHIFT),
            ]
        };
        let mut steps = Vec::new();
        ctx.run_pass(
            egui::RawInput {
                events: events(),
                ..Default::default()
            },
            |ctx| {
                take_arrow_keys(ctx, &mut steps);
                assert_eq!(steps, [Direction::Previous]);
                assert_eq!(ctx.input(|input| input.events.len()), 1);
            },
        )
        .drop_without_applying_deltas();

        let mut query = String::new();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.text_edit_singleline(&mut query).request_focus();
            });
        })
        .drop_without_applying_deltas();
        ctx.run_pass(
            egui::RawInput {
                events: events(),
                ..Default::default()
            },
            |ctx| {
                assert!(ctx.text_edit_focused());
                take_arrow_keys(ctx, &mut steps);
                assert!(steps.is_empty());
                assert_eq!(ctx.input(|input| input.events.len()), 2);
            },
        )
        .drop_without_applying_deltas();
    }
}
