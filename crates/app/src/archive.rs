use eframe::egui;
use sevenz_rust2::{ArchiveReader, Password};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use tempfile::TempDir;

#[derive(Clone, Copy)]
pub enum Format {
    Zip,
    SevenZip,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?;
        if extension.eq_ignore_ascii_case("zip") {
            Some(Self::Zip)
        } else if extension.eq_ignore_ascii_case("7z") {
            Some(Self::SevenZip)
        } else {
            None
        }
    }
}

pub struct Browser {
    pending: HashSet<PathBuf>,
    extracted: Vec<Extraction>,
    tx: Sender<Completion>,
    rx: Receiver<Completion>,
}

struct Extraction {
    directory: TempDir,
    source: PathBuf,
    root: PathBuf,
}

struct Completion {
    pane: usize,
    source: PathBuf,
    result: io::Result<Extraction>,
}

impl Default for Browser {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            pending: HashSet::new(),
            extracted: Vec::new(),
            tx,
            rx,
        }
    }
}

impl Browser {
    pub fn start(&mut self, ctx: &egui::Context, pane: usize, source: PathBuf, format: Format) {
        if !self.pending.insert(source.clone()) {
            return;
        }
        let tx = self.tx.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let result = extract(&source, format);
            let _ = tx.send(Completion {
                pane,
                source,
                result,
            });
            repaint.request_repaint();
        });
    }

    pub fn is_extracting(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn poll(&mut self) -> Option<(usize, PathBuf, io::Result<PathBuf>)> {
        let Completion {
            pane,
            source,
            result,
        } = self.rx.try_recv().ok()?;
        self.pending.remove(&source);
        let result = result.map(|extraction| {
            let root = extraction.root.clone();
            self.extracted.push(extraction);
            root
        });
        Some((pane, source, result))
    }

    pub fn containing_folder(&self, root: &Path) -> Option<&Path> {
        self.extracted
            .iter()
            .find(|archive| archive.root == root)?
            .source
            .parent()
    }

    pub fn is_temporary(&self, path: &Path) -> bool {
        self.extracted
            .iter()
            .any(|archive| path.starts_with(archive.directory.path()))
    }

    pub fn persistent_folder<'a>(&'a self, mut path: &'a Path) -> &'a Path {
        for archive in self.extracted.iter().rev() {
            if path.starts_with(archive.directory.path()) {
                path = archive.source.parent().unwrap_or(path);
            }
        }
        path
    }
}

fn extract(source: &Path, format: Format) -> io::Result<Extraction> {
    let file_name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let file = BufReader::new(File::open(source)?);
    let directory = tempfile::Builder::new()
        .prefix("winfinder-archive-")
        .tempdir()?;
    let root = directory.path().join(file_name);
    fs::create_dir(&root)?;

    match format {
        Format::Zip => {
            let mut archive = zip::ZipArchive::new(file)?;
            for index in 0..archive.len() {
                let mut entry = archive.by_index(index)?;
                if !entry.is_symlink() {
                    let path = entry_path(&root, entry.name())?;
                    write_entry(&path, entry.is_dir(), &mut entry)?;
                }
            }
        }
        Format::SevenZip => {
            let mut archive =
                ArchiveReader::new(file, Password::empty()).map_err(io::Error::other)?;
            archive.set_thread_count(2);
            archive
                .for_each_entries(|entry, reader| {
                    let attributes = entry.windows_attributes();
                    let is_reparse_point = attributes & 0x400 != 0;
                    let is_unix_link = (attributes >> 16) & 0xf000 == 0xa000;
                    if !entry.is_anti_item() && !is_reparse_point && !is_unix_link {
                        let path = entry_path(&root, entry.name())?;
                        write_entry(&path, entry.is_directory(), reader)?;
                    }
                    Ok(true)
                })
                .map_err(io::Error::other)?;
        }
    }
    Ok(Extraction {
        directory,
        source: source.to_owned(),
        root,
    })
}

fn entry_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("잘못된 압축 항목 경로: {name}"),
        )
    };
    if name.starts_with(['/', '\\']) || name.is_empty() {
        return Err(invalid());
    }

    let mut path = root.to_owned();
    for part in name
        .split(['/', '\\'])
        .filter(|part| !matches!(*part, "" | "."))
    {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(
                stem.get(3..),
                Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            );
        if reserved
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|ch| ch.is_control() || ":<>\"|?*".contains(ch))
        {
            return Err(invalid());
        }
        path.push(part);
    }
    Ok(path)
}

fn write_entry(path: &Path, directory: bool, reader: &mut dyn Read) -> io::Result<()> {
    if directory {
        return fs::create_dir_all(path);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    io::copy(reader, &mut File::create_new(path)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn extracts_nested_files_and_empty_folders_from_zip_and_seven_zip() {
        let workspace = tempfile::tempdir().unwrap();
        let zip_path = workspace.path().join("sample.ZIP");
        let seven_zip_path = workspace.path().join("sample.7z");
        let text_path = "폴더/내용.txt";
        let empty_path = "폴더/빈 폴더";
        let contents = b"winFinder archive sample";

        let mut zip = zip::ZipWriter::new(File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        zip.add_directory(empty_path, options).unwrap();
        zip.start_file(
            text_path,
            options.compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
        zip.write_all(contents).unwrap();
        drop(zip.finish().unwrap());

        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut seven_zip = ArchiveWriter::create(&seven_zip_path).unwrap();
        seven_zip
            .push_archive_entry::<&[u8]>(ArchiveEntry::new_directory(empty_path), None)
            .unwrap();
        seven_zip
            .push_archive_entry(ArchiveEntry::new_file(text_path), Some(contents.as_slice()))
            .unwrap();
        drop(seven_zip.finish().unwrap());

        for path in [zip_path, seven_zip_path] {
            let extracted = extract(&path, Format::from_path(&path).unwrap()).unwrap();
            assert_eq!(fs::read(extracted.root.join(text_path)).unwrap(), contents);
            assert!(extracted.root.join(empty_path).is_dir());
            let root = extracted.root.clone();
            drop(extracted);
            assert!(!root.exists());
        }
    }

    #[test]
    fn rejects_archive_paths_that_cannot_be_safely_written_on_windows() {
        let root = Path::new("archive");
        for name in [
            "../sibling",
            "nested/../../file",
            "/absolute",
            "\\rooted",
            "C:drive",
            "folder/file:stream",
            "folder/NUL.txt",
            "folder/name. ",
        ] {
            assert!(entry_path(root, name).is_err(), "{name}");
        }
        assert_eq!(
            entry_path(root, "./nested\\file.txt").unwrap(),
            root.join("nested").join("file.txt")
        );
    }
}
