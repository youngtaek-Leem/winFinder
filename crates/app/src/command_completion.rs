use eframe::egui::{self, Key, Modifiers, TextEdit};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

const CMD_BUILTINS: &str = "assoc break call cd chdir cls color copy date del dir echo +    endlocal erase exit for ftype goto if md mkdir mklink move path pause popd prompt +    pushd rd rem ren rename rmdir set setlocal shift start time title type ver verify vol";

#[derive(Default)]
pub(crate) struct CommandInput {
    pub(crate) text: String,
    completion: Option<Completion>,
}

struct Completion {
    directory: PathBuf,
    line: String,
    token: Range<usize>,
    candidates: Vec<String>,
    index: usize,
}

impl CommandInput {
    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        id: egui::Id,
        width: f32,
        directory: Option<&Path>,
    ) -> egui::Response {
        let mut tab = None;
        if ui.memory(|memory| memory.has_focus(id)) {
            tab = ui.input_mut(|input| {
                if input.consume_key(Modifiers::SHIFT, Key::Tab) {
                    Some(true)
                } else if input.consume_key(Modifiers::NONE, Key::Tab) {
                    Some(false)
                } else {
                    None
                }
            });
        }
        if tab.is_some() {
            ui.memory_mut(|memory| memory.move_focus(egui::FocusDirection::None));
        }

        let output = TextEdit::singleline(&mut self.text)
            .id(id)
            .lock_focus(true)
            .desired_width(width)
            .min_size(egui::vec2(0.0, ui.spacing().interact_size.y))
            .hint_text("명령어 입력 후 Enter · Tab 자동 완성")
            .show(ui);
        if output.response.changed() || !output.response.has_focus() {
            self.completion = None;
        }
        if let (Some(backward), Some(directory), Some(cursor)) =
            (tab, directory, output.cursor_range)
            && let Some(index) = self.complete(directory, cursor.primary.index.into(), backward)
        {
            let mut state = output.state;
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(index),
                )));
            state.store(ui.ctx(), id);
            ui.ctx().request_repaint();
        }
        output.response.response
    }

    fn complete(&mut self, directory: &Path, cursor: usize, backward: bool) -> Option<usize> {
        let caret = self
            .text
            .char_indices()
            .nth(cursor)
            .map_or(self.text.len(), |(index, _)| index);
        if let Some(completion) = self.completion.as_mut().filter(|completion| {
            completion.directory == directory
                && completion.line == self.text
                && completion.token.end == caret
        }) {
            let len = completion.candidates.len();
            completion.index = if backward {
                (completion.index + len - 1) % len
            } else {
                (completion.index + 1) % len
            };
        } else {
            self.completion = None;
            let (token, command) = token_at(&self.text, caret);
            let raw_prefix = &self.text[token.start..caret];
            let prefix = raw_prefix.trim_matches('"');
            let candidates = candidates(directory, prefix, command, raw_prefix.starts_with('"'));
            if candidates.is_empty() {
                return None;
            }
            let index = if backward { candidates.len() - 1 } else { 0 };
            self.completion = Some(Completion {
                directory: directory.to_path_buf(),
                line: String::new(),
                token,
                candidates,
                index,
            });
        }
        let completion = self.completion.as_mut()?;
        let replacement = &completion.candidates[completion.index];
        self.text
            .replace_range(completion.token.clone(), replacement);
        completion.token.end = completion.token.start + replacement.len();
        completion.line.clone_from(&self.text);
        Some(self.text[..completion.token.end].chars().count())
    }
}

fn token_at(line: &str, caret: usize) -> (Range<usize>, Option<&str>) {
    let mut start = 0;
    let mut command = None;
    let mut quoted = false;
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '^' && !quoted {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if !quoted && (ch.is_whitespace() || matches!(ch, '&' | '|' | '<' | '>' | '(' | ')'))
        {
            if caret <= index {
                return (start..index, command);
            }
            if start < index {
                command = command.or(Some(line[start..index].trim_matches('"')));
            }
            if matches!(ch, '&' | '|' | '(') {
                command = None;
            }
            start = index + ch.len_utf8();
        }
    }
    (start..line.len(), command)
}

fn candidates(directory: &Path, prefix: &str, command: Option<&str>, quoted: bool) -> Vec<String> {
    let separator = prefix.rfind(['\\', '/']).map_or_else(
        || {
            if prefix.as_bytes().get(1) == Some(&b':') {
                2
            } else {
                0
            }
        },
        |i| i + 1,
    );
    let (parent, name) = prefix.split_at(separator);
    let name = name.to_lowercase();
    let folders_only = command.is_some_and(|command| {
        ["cd", "chdir", "pushd"]
            .iter()
            .any(|builtin| command.eq_ignore_ascii_case(builtin))
    });
    let mut matches = BTreeMap::new();
    let mut add = |text: String| {
        matches.entry(text.to_lowercase()).or_insert(text);
    };
    if let Ok(entries) = std::fs::read_dir(directory.join(parent)) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if file_name.to_lowercase().starts_with(&name)
                && (!folders_only || entry.path().is_dir())
            {
                add(format!("{parent}{file_name}"));
            }
        }
    }
    if separator == 0 && command.is_none() && !name.is_empty() {
        for builtin in CMD_BUILTINS.split_ascii_whitespace() {
            if builtin.starts_with(&name) {
                add(builtin.to_owned());
            }
        }
        add_path_commands(&name, &mut add);
    }
    matches
        .into_values()
        .map(|text| {
            if quoted || text.contains(|ch: char| ch.is_whitespace() || "&|<>()^".contains(ch)) {
                format!("\"{text}\"")
            } else {
                text
            }
        })
        .collect()
}

fn add_path_commands(prefix: &str, add: &mut impl FnMut(String)) {
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let Some(path) = std::env::var_os("PATH") else {
        return;
    };
    for directory in std::env::split_paths(&path) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !name.to_lowercase().starts_with(prefix) {
                continue;
            }
            if let Some((stem, extension)) = name.rsplit_once('.')
                && extensions.split(';').any(|expected| {
                    expected
                        .trim_start_matches('.')
                        .eq_ignore_ascii_case(extension)
                })
                && entry.path().is_file()
            {
                add(if prefix.contains('.') { name } else { stem }.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_edit_keeps_tab_focus_and_cycles_quoted_directory_matches() {
        let directory =
            std::env::temp_dir().join(format!("winfinder-completion-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        for name in ["보고서 01", "보고서 02"] {
            std::fs::create_dir(directory.join(name)).unwrap();
        }
        let file = directory.join("보고서 00.txt");
        std::fs::write(&file, "").unwrap();

        let ctx = egui::Context::default();
        let mut command = CommandInput::default();
        let mut frame = |request_focus, events| {
            let mut focused = false;
            ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let id = ui.make_persistent_id("cmd");
                        let response = command.show(ui, id, 300.0, Some(&directory));
                        if request_focus {
                            response.request_focus();
                        }
                        focused = response.has_focus();
                    });
                },
            )
            .drop_without_applying_deltas();
            (command.text.clone(), focused)
        };
        let tab = |modifiers| egui::Event::Key {
            key: Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(true, vec![]);
        assert_eq!(
            frame(
                false,
                vec![egui::Event::Text("cd 보고".into()), tab(Modifiers::NONE)]
            ),
            ("cd \"보고서 01\"".into(), true),
        );
        assert_eq!(
            frame(false, vec![tab(Modifiers::NONE)]),
            ("cd \"보고서 02\"".into(), true)
        );
        assert_eq!(
            frame(false, vec![tab(Modifiers::SHIFT)]),
            ("cd \"보고서 01\"".into(), true)
        );
        assert!(
            candidates(&directory, "di", None, false)
                .iter()
                .any(|item| item == "dir")
        );

        std::fs::remove_file(file).unwrap();
        for name in ["보고서 01", "보고서 02"] {
            std::fs::remove_dir(directory.join(name)).unwrap();
        }
        std::fs::remove_dir(directory).unwrap();
    }
}
