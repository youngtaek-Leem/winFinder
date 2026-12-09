use eframe::egui::{self, Align, Ui};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

type Children = std::io::Result<Arc<Vec<PathBuf>>>;
const MAX_DEPTH: usize = 64;

pub struct DriveTree {
    current: Option<PathBuf>,
    branch: Vec<PathBuf>,
    scroll_to_current: bool,
    expanded: HashSet<PathBuf>,
    pending: HashSet<PathBuf>,
    children: HashMap<PathBuf, Children>,
    tx: Sender<(PathBuf, Children)>,
    rx: Receiver<(PathBuf, Children)>,
}

impl DriveTree {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            current: None,
            branch: Vec::new(),
            scroll_to_current: false,
            expanded: HashSet::new(),
            pending: HashSet::new(),
            children: HashMap::new(),
            tx,
            rx,
        }
    }

    pub fn follows(&self, current: Option<&Path>) -> bool {
        self.current.as_deref() == current
    }

    pub fn show(&mut self, ui: &mut Ui, current: Option<&Path>) -> Option<PathBuf> {
        while let Ok((parent, result)) = self.rx.try_recv() {
            self.pending.remove(&parent);
            self.scroll_to_current |= self.branch.split_last().is_some_and(|(_, parents)| {
                parents.iter().any(|path| path_key(path) == parent)
                    && parents
                        .iter()
                        .all(|path| self.expanded.contains(&path_key(path)))
            });
            self.children.insert(parent, result);
        }
        let roots = winfinder_core::roots();
        if !self.follows(current) {
            self.current = current.map(Path::to_path_buf);
            self.branch = current.map_or_else(Vec::new, |path| drive_branch(&roots, path));
            if let Some((_, parents)) = self.branch.split_last() {
                self.expanded
                    .extend(parents.iter().map(|path| path_key(path)));
            }
            self.scroll_to_current = !self.branch.is_empty();
        }

        let mut target = None;
        for root in roots {
            self.draw(ui, &root, 0, &mut target);
        }
        target
    }

    fn draw(&mut self, ui: &mut Ui, path: &Path, depth: usize, target: &mut Option<PathBuf>) {
        let key = path_key(path);
        let on_branch = self.branch.get(depth).is_some_and(|p| path_key(p) == key);
        let selected = on_branch && self.branch.len() == depth + 1;
        let next = on_branch
            .then(|| self.branch.get(depth + 1))
            .flatten()
            .cloned();
        ui.push_id(path, |ui| {
            ui.horizontal(|ui| {
                let indent = (depth as f32 * 12.0).min((ui.available_width() - 60.0).max(0.0));
                ui.add_space(indent);
                let expanded = self.expanded.contains(&key);
                if ui
                    .add_enabled(
                        depth < MAX_DEPTH,
                        egui::Button::new(if expanded { "▾" } else { "▸" }).small(),
                    )
                    .clicked()
                    && !self.expanded.remove(&key)
                {
                    self.expanded.insert(key.clone());
                    self.children.remove(&key);
                }
                let label = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                let row = ui
                    .add(egui::Button::selectable(selected, label).truncate())
                    .on_hover_text(path.display().to_string());
                if selected && self.scroll_to_current {
                    row.scroll_to_me(Some(Align::Center));
                    self.scroll_to_current = false;
                }
                if row.clicked() {
                    *target = Some(path.to_path_buf());
                }
            });
        });

        if depth >= MAX_DEPTH || !self.expanded.contains(&key) {
            return;
        }
        let mut dirs = match self.children.get(&key) {
            Some(Ok(dirs)) => dirs.clone(),
            Some(Err(error)) => {
                ui.add(
                    egui::Label::new(format!("폴더 목록을 읽을 수 없습니다 ({error})")).truncate(),
                )
                .on_hover_text(error.to_string());
                Arc::default()
            }
            None => {
                self.load(ui.ctx(), path, key);
                Arc::default()
            }
        };
        if let Some(next) = next
            && !dirs.iter().any(|dir| path_key(dir) == path_key(&next))
        {
            let dirs = Arc::make_mut(&mut dirs);
            dirs.push(next);
            sort_dirs(dirs);
        }
        for child in dirs.iter() {
            self.draw(ui, child, depth + 1, target);
        }
    }

    fn load(&mut self, ctx: &egui::Context, path: &Path, key: PathBuf) {
        if !self.pending.insert(key.clone()) {
            return;
        }
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let result = std::fs::read_dir(&path).map(|entries| {
                let mut dirs: Vec<_> = entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| entry.path())
                    .collect();
                sort_dirs(&mut dirs);
                Arc::new(dirs)
            });
            let _ = tx.send((key, result));
            ctx.request_repaint();
        });
    }
}

fn sort_dirs(dirs: &mut [PathBuf]) {
    dirs.sort_by_cached_key(|dir| {
        dir.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
}

fn drive_branch(roots: &[PathBuf], path: &Path) -> Vec<PathBuf> {
    let Some(root) = path
        .ancestors()
        .last()
        .and_then(|base| roots.iter().find(|root| path_key(root) == path_key(base)))
    else {
        return Vec::new();
    };
    let mut branch = vec![root.clone()];
    for part in path.components() {
        match part {
            Component::Normal(name) => branch.push(branch.last().unwrap().join(name)),
            Component::ParentDir if branch.len() > 1 => {
                branch.pop();
            }
            _ => {}
        }
    }
    if branch.len() <= MAX_DEPTH + 1 {
        branch
    } else {
        Vec::new()
    }
}

fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = path.to_string_lossy();
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        PathBuf::from(path.to_lowercase())
    }
    #[cfg(not(windows))]
    path.to_path_buf()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn drive_branch_tracks_mixed_case_verbatim_and_parent_paths() {
        let roots = [PathBuf::from(r"C:\"), PathBuf::from(r"D:\")];
        assert_eq!(
            drive_branch(&roots, Path::new(r"c:\Work\Parent\..\Nested")),
            [r"C:\", r"C:\Work", r"C:\Work\Nested"].map(PathBuf::from)
        );
        assert_eq!(
            drive_branch(&roots, Path::new(r"\\?\d:\Data")),
            [r"D:\", r"D:\Data"].map(PathBuf::from)
        );
        assert!(drive_branch(&roots, Path::new(r"\\server\share\Nested")).is_empty());
    }
}
