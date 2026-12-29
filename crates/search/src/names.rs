use crate::{
    ContentHit, FileHit, HitMetadata, NameSearchMode, ResultOrder, Results, contains, io_path,
};
use memchr::memmem::Finder;
use memmap2::Mmap;
use rayon::prelude::*;
use rkyv::rancor::Error;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use winfinder_core::{Entry, OneDriveStatus, fs::list_search_dir};

use crate::RESULT_PAGE_SIZE as LIMIT;
const SNAPSHOT_VERSION: u32 = 2;

#[derive(Clone, rkyv::Archive, rkyv::Serialize)]
pub(crate) struct Record {
    display_path: String,
    #[cfg(windows)]
    exact_path: Option<Vec<u16>>,
    lower: String,
    initials: String,
    extension: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub online: bool,
}

impl Record {
    fn new(entry: Entry) -> Self {
        let path = crate::display_path(&entry.path);
        let display_path = path.to_string_lossy().into_owned();
        let lower = display_path.to_lowercase().replace('\\', "/");
        Self {
            initials: initials(&lower),
            lower,
            #[cfg(windows)]
            exact_path: exact_path(&path),
            display_path,
            extension: entry.extension,
            is_dir: entry.is_dir,
            size: entry.size,
            modified: entry
                .modified
                .and_then(|time| {
                    time.duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|duration| i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX))
                })
                .unwrap_or(-1),
            created: entry
                .created
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
                .unwrap_or(-1),
            online: entry.one_drive == Some(OneDriveStatus::OnlineOnly)
                || entry.attributes & crate::RECALL_OR_OFFLINE != 0,
        }
    }

    pub fn path(&self) -> PathBuf {
        #[cfg(windows)]
        if let Some(wide) = &self.exact_path {
            return path_from_wide(wide.iter().copied());
        }
        PathBuf::from(&self.display_path)
    }
}

#[derive(Clone)]
pub(crate) struct LiveRecord {
    record: Record,
    status: Option<OneDriveStatus>,
}

impl LiveRecord {
    fn new(entry: Entry) -> Self {
        let status = entry.one_drive;
        Self {
            record: Record::new(entry),
            status,
        }
    }

    fn metadata(&self) -> HitMetadata {
        metadata(self.modified, self.status)
    }

    fn fields(&self) -> NameFields<'_> {
        NameFields {
            is_dir: self.is_dir,
            lower: &self.lower,
            initials: &self.initials,
            extension: &self.extension,
            metadata: self.metadata(),
        }
    }
}

impl Deref for LiveRecord {
    type Target = Record;

    fn deref(&self) -> &Record {
        &self.record
    }
}

impl ArchivedRecord {
    fn metadata(&self) -> HitMetadata {
        metadata(
            self.modified.to_native(),
            self.online.then_some(OneDriveStatus::OnlineOnly),
        )
    }

    fn fields(&self) -> NameFields<'_> {
        NameFields {
            is_dir: self.is_dir,
            lower: self.lower.as_str(),
            initials: self.initials.as_str(),
            extension: self.extension.as_str(),
            metadata: self.metadata(),
        }
    }

    fn path(&self) -> PathBuf {
        #[cfg(windows)]
        if let Some(wide) = self.exact_path.as_ref() {
            return path_from_wide(wide.iter().map(|value| value.to_native()));
        }
        PathBuf::from(self.display_path.as_str())
    }
}

fn metadata(modified: i64, status: Option<OneDriveStatus>) -> HitMetadata {
    HitMetadata {
        modified: (modified >= 0).then_some(modified),
        created: None,
        status,
    }
}

#[cfg(windows)]
fn exact_path(path: &Path) -> Option<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    path.to_str()
        .is_none()
        .then(|| path.as_os_str().encode_wide().collect())
}

#[cfg(windows)]
fn path_from_wide(wide: impl Iterator<Item = u16>) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let wide: Vec<_> = wide.collect();
    PathBuf::from(std::ffi::OsString::from_wide(&wide))
}

mod legacy {
    #[derive(rkyv::Archive, rkyv::Serialize)]
    pub(super) struct Record {
        pub display_path: String,
        #[cfg(windows)]
        pub exact_path: Option<Vec<u16>>,
        pub lower: String,
        pub initials: String,
        pub extension: String,
        pub is_dir: bool,
        pub size: u64,
        pub modified: i64,
        pub online: bool,
    }
    #[derive(rkyv::Archive, rkyv::Serialize)]
    #[allow(dead_code)] // Also serialized by the migration fixture.
    pub(super) struct Snapshot {
        pub version: u32,
        pub roots: Vec<String>,
        pub records: Vec<Record>,
    }
}
impl legacy::ArchivedRecord {
    fn path(&self) -> PathBuf {
        #[cfg(windows)]
        if let Some(wide) = self.exact_path.as_ref() {
            return path_from_wide(wide.iter().map(|v| v.to_native()));
        }
        PathBuf::from(self.display_path.as_str())
    }
    fn metadata(&self) -> HitMetadata {
        metadata(
            self.modified.to_native(),
            self.online.then_some(OneDriveStatus::OnlineOnly),
        )
    }
    fn fields(&self) -> NameFields<'_> {
        NameFields {
            is_dir: self.is_dir,
            lower: self.lower.as_str(),
            initials: self.initials.as_str(),
            extension: self.extension.as_str(),
            metadata: self.metadata(),
        }
    }
}
fn legacy_archived(map: &Mmap) -> &legacy::ArchivedSnapshot {
    unsafe { rkyv::access_unchecked::<legacy::ArchivedSnapshot>(map) }
}
pub(crate) enum Catalog {
    Cached(Mmap),
    Legacy(Mmap),
    Live(Vec<LiveRecord>),
}

#[derive(rkyv::Archive, rkyv::Serialize)]
struct Snapshot {
    version: u32,
    roots: Vec<String>,
    records: Vec<Record>,
}

impl Catalog {
    pub(crate) fn load_existing(path: &Path) -> Option<Self> {
        let file = File::open(path).ok()?;
        let map = unsafe { Mmap::map(&file).ok()? };
        if rkyv::access::<ArchivedSnapshot, Error>(&map)
            .ok()
            .is_some_and(|s| s.version == SNAPSHOT_VERSION)
        {
            return Some(Self::Cached(map));
        }
        if rkyv::access::<legacy::ArchivedSnapshot, Error>(&map)
            .ok()
            .is_some_and(|s| s.version == 1)
        {
            return Some(Self::Legacy(map));
        }
        None
    }
    pub fn load(path: &Path, roots: &[PathBuf]) -> Option<Self> {
        let catalog = Self::load_existing(path)?;
        let saved = match &catalog {
            Self::Cached(map) => &archived(map).roots,
            Self::Legacy(map) => &legacy_archived(map).roots,
            _ => unreachable!(),
        };
        if saved.len() != roots.len()
            || saved
                .iter()
                .zip(roots)
                .any(|(a, b)| a.as_str() != b.to_string_lossy())
        {
            return None;
        }
        Some(catalog)
    }
    pub(crate) fn has_creation_dates(&self) -> bool {
        !matches!(self, Self::Legacy(_))
    }
    pub fn len(&self) -> usize {
        match self {
            Self::Cached(map) => archived(map).records.len(),
            Self::Legacy(map) => legacy_archived(map).records.len(),
            Self::Live(records) => records.len(),
        }
    }

    pub fn search(
        &self,
        input: &str,
        mode: NameSearchMode,
        roots: &[PathBuf],
        offset: usize,
        order: Option<ResultOrder>,
    ) -> Results<FileHit> {
        let query = NameQuery::new(input, mode);
        if query.is_empty() {
            return Results::default();
        }
        match self {
            Self::Cached(map) => search(
                &archived(map).records,
                &query,
                roots,
                offset,
                order,
                ArchivedRecord::path,
                ArchivedRecord::fields,
            ),
            Self::Legacy(map) => search(
                &legacy_archived(map).records,
                &query,
                roots,
                offset,
                order,
                legacy::ArchivedRecord::path,
                legacy::ArchivedRecord::fields,
            ),
            Self::Live(records) => search(
                records,
                &query,
                roots,
                offset,
                order,
                |entry| entry.path(),
                LiveRecord::fields,
            ),
        }
    }

    pub(crate) fn visit_research(
        &self,
        input: &str,
        mode: NameSearchMode,
        all_terms: bool,
        roots: &[PathBuf],
        running: impl Fn() -> bool + Sync,
        mut visit: impl FnMut(FileHit) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut query = NameQuery::new(input, mode);
        if all_terms {
            query.phrase = None;
        }
        let mut check = |path: PathBuf, fields: NameFields<'_>, created: i64| {
            if roots.iter().any(|root| contains(root, &path)) {
                let mut metadata = fields.metadata;
                metadata.created = (created >= 0).then_some(created);
                visit(FileHit {
                    path,
                    is_dir: fields.is_dir,
                    metadata,
                })?;
            }
            Ok::<_, io::Error>(())
        };
        match self {
            Self::Cached(map) => {
                let entries = &archived(map).records;
                for i in research_matches(entries, &query, ArchivedRecord::fields, &running)? {
                    let entry = &entries[i];
                    check(entry.path(), entry.fields(), entry.created.to_native())?;
                }
            }
            Self::Legacy(map) => {
                let entries = &legacy_archived(map).records;
                for i in
                    research_matches(entries, &query, legacy::ArchivedRecord::fields, &running)?
                {
                    let entry = &entries[i];
                    check(entry.path(), entry.fields(), -1)?;
                }
            }
            Self::Live(entries) => {
                for i in research_matches(entries, &query, LiveRecord::fields, &running)? {
                    let entry = &entries[i];
                    check(entry.path(), entry.fields(), entry.created)?;
                }
            }
        }
        Ok(())
    }

    pub fn fill_content_metadata(&self, hits: &mut [ContentHit]) {
        if hits.is_empty() {
            return;
        }
        let keys: Vec<_> = hits
            .iter()
            .map(|hit| {
                let path = hit.location.path.to_string_lossy();
                if cfg!(windows) {
                    path.to_lowercase().replace('\\', "/")
                } else {
                    path.into_owned()
                }
            })
            .collect();
        let mut data: HashMap<&str, Option<HitMetadata>> =
            keys.iter().map(|key| (key.as_str(), None)).collect();
        let mut remaining = data.len();
        let mut record = |lower: &str, display: &str, metadata| {
            let key = if cfg!(windows) { lower } else { display };
            if let Some(slot) = data.get_mut(key)
                && slot.is_none()
            {
                *slot = Some(metadata);
                remaining -= 1;
            }
            remaining == 0
        };
        match self {
            Self::Cached(map) => {
                for entry in archived(map).records.iter() {
                    if record(
                        entry.lower.as_str(),
                        entry.display_path.as_str(),
                        entry.metadata(),
                    ) {
                        break;
                    }
                }
            }
            Self::Legacy(map) => {
                for entry in legacy_archived(map).records.iter() {
                    if record(
                        entry.lower.as_str(),
                        entry.display_path.as_str(),
                        entry.metadata(),
                    ) {
                        break;
                    }
                }
            }
            Self::Live(entries) => {
                for entry in entries {
                    if record(&entry.lower, &entry.display_path, entry.metadata()) {
                        break;
                    }
                }
            }
        }
        for (hit, key) in hits.iter_mut().zip(&keys) {
            hit.metadata = data[key.as_str()].unwrap_or_default();
        }
    }
}

fn archived(map: &Mmap) -> &ArchivedSnapshot {
    // The bytecheck validation in load() and immutable file lifetime cover all readers.
    unsafe { rkyv::access_unchecked::<ArchivedSnapshot>(map) }
}

pub(crate) fn save(path: &Path, records: Vec<LiveRecord>, roots: &[PathBuf]) -> io::Result<()> {
    let snapshot = Snapshot {
        version: SNAPSHOT_VERSION,
        roots: roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect(),
        records: records.into_iter().map(|entry| entry.record).collect(),
    };
    let bytes = rkyv::to_bytes::<Error>(&snapshot).map_err(io::Error::other)?;
    let staging = path.with_extension("pending");
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&staging)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(staging, path)
}

// Parallel preselection keeps only record indices (8 bytes/match), not paths or sources.
// Indexed chunk collection preserves deterministic traversal order across requests.
fn research_matches<T: Sync>(
    entries: &[T],
    query: &NameQuery<'_>,
    fields: impl Fn(&T) -> NameFields<'_> + Sync,
    running: &(impl Fn() -> bool + Sync),
) -> io::Result<Vec<usize>> {
    let chunks: io::Result<Vec<Vec<usize>>> = entries
        .par_chunks(16_384)
        .enumerate()
        .map(|(chunk, entries)| {
            let mut matches = Vec::new();
            for (offset, entry) in entries.iter().enumerate() {
                if offset % 1024 == 0 && !running() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "request cancelled or timed out",
                    ));
                }
                let fields = fields(entry);
                if query.matches(
                    fields.is_dir,
                    fields.lower,
                    fields.initials,
                    fields.extension,
                ) {
                    matches.push(chunk * 16_384 + offset);
                }
            }
            Ok(matches)
        })
        .collect();
    Ok(chunks?.into_iter().flatten().collect())
}

struct NameFields<'a> {
    is_dir: bool,
    lower: &'a str,
    initials: &'a str,
    extension: &'a str,
    metadata: HitMetadata,
}

fn search<T: Sync>(
    entries: &[T],
    query: &NameQuery<'_>,
    roots: &[PathBuf],
    offset: usize,
    order: Option<ResultOrder>,
    path: impl Fn(&T) -> PathBuf + Sync,
    fields: impl Fn(&T) -> NameFields<'_> + Sync,
) -> Results<FileHit> {
    #[cfg(windows)]
    let prefixes: Vec<_> = roots
        .iter()
        .map(|root| root.to_string_lossy().to_lowercase().replace('\\', "/"))
        .collect();
    let limit = if order.is_some() { usize::MAX } else { LIMIT };
    let skip = if order.is_some() { 0 } else { offset };
    let collect = |entries: &[T], skip: usize| {
        let mut total = 0;
        let mut hits = Vec::new();
        for entry in entries {
            let NameFields {
                is_dir,
                lower,
                initials,
                extension,
                metadata,
            } = fields(entry);
            if query.matches(is_dir, lower, initials, extension) {
                #[cfg(windows)]
                let in_scope = prefixes.iter().any(|root| {
                    lower.strip_prefix(root).is_some_and(|tail| {
                        tail.is_empty() || root.ends_with('/') || tail.starts_with('/')
                    })
                });
                #[cfg(not(windows))]
                let in_scope = roots.iter().any(|root| contains(root, &path(entry)));
                if in_scope {
                    total += 1;
                    if total > skip && hits.len() < limit {
                        hits.push(FileHit {
                            path: path(entry),
                            is_dir,
                            metadata,
                        });
                    }
                }
            }
        }
        Results { total, hits }
    };
    let mut results = if skip != 0 || entries.len() < 20_000 {
        collect(entries, skip)
    } else {
        let chunks: Vec<_> = entries
            .par_chunks(16_384)
            .map(|chunk| collect(chunk, 0))
            .collect();
        let mut results = Results::default();
        for chunk in chunks {
            results.total += chunk.total;
            results
                .hits
                .extend(chunk.hits.into_iter().take(limit - results.hits.len()));
        }
        results
    };
    if let Some(order) = order {
        order.files(&mut results.hits);
        results.page(offset);
    }
    results
}

struct NameQuery<'a> {
    words: Vec<Finder<'static>>,
    phrase: Option<regex::Regex>,
    extensions: Vec<Vec<String>>,
    folders: bool,
    files: bool,
    input: &'a str,
    mode: NameSearchMode,
}

impl<'a> NameQuery<'a> {
    fn new(input: &'a str, mode: NameSearchMode) -> Self {
        let mut query = Self {
            words: Vec::new(),
            phrase: None,
            extensions: Vec::new(),
            folders: false,
            files: false,
            input,
            mode,
        };
        let mut words = Vec::new();
        for item in input.trim().trim_matches('"').split_whitespace() {
            let item = item.to_lowercase().replace('\\', "/");
            let term = if let Some(extensions) = item.strip_prefix("ext:") {
                query.extensions.push(
                    extensions
                        .split(';')
                        .map(|ext| ext.trim_start_matches('.').to_owned())
                        .filter(|ext| !ext.is_empty())
                        .collect(),
                );
                continue;
            } else if let Some(term) = item.strip_prefix("folder:") {
                query.folders = true;
                term
            } else if let Some(term) = item.strip_prefix("file:") {
                query.files = true;
                term
            } else {
                &item
            };
            if !term.is_empty() {
                words.push(term.to_owned());
            }
        }
        if words.len() > 1 {
            let pattern = words
                .iter()
                .map(|word| regex::escape(word))
                .collect::<Vec<_>>()
                .join(r"[\s_]*");
            query.phrase = regex::Regex::new(&pattern).ok();
        }
        query.words = words
            .iter()
            .map(|word| Finder::new(word).into_owned())
            .collect();
        query
    }

    fn is_empty(&self) -> bool {
        self.input.trim().is_empty()
    }

    fn matches(&self, is_dir: bool, lower: &str, initials: &str, extension: &str) -> bool {
        let type_matches = match self.mode {
            NameSearchMode::FileName => !is_dir,
            NameSearchMode::FolderName => is_dir,
            NameSearchMode::FullPath => true,
        };
        if !type_matches
            || (self.folders && !is_dir)
            || (self.files && is_dir)
            || self
                .extensions
                .iter()
                .any(|items| is_dir || !items.iter().any(|item| item == extension))
        {
            return false;
        }
        let (lower, initials) = match self.mode {
            NameSearchMode::FullPath => (lower, initials),
            _ => (
                lower.rsplit('/').next().unwrap_or(lower),
                initials.rsplit('/').next().unwrap_or(initials),
            ),
        };
        match &self.phrase {
            Some(phrase) => phrase.is_match(lower) || phrase.is_match(initials),
            None => self.words.iter().all(|word| {
                word.find(lower.as_bytes()).is_some() || word.find(initials.as_bytes()).is_some()
            }),
        }
    }
}

fn initials(value: &str) -> String {
    const INITIALS: [char; 19] = [
        'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ',
        'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
    ];
    value
        .chars()
        .map(|ch| match ch {
            '가'..='힣' => INITIALS[(ch as usize - '가' as usize) / 588],
            _ => ch,
        })
        .collect()
}

pub(crate) struct UnreadableDirectory {
    pub path: PathBuf,
    pub error: Option<io::Error>,
}

pub(crate) fn scan(
    roots: &[PathBuf],
    excluded: &Path,
    current: impl Fn() -> bool,
) -> Option<(Vec<LiveRecord>, Vec<UnreadableDirectory>)> {
    let mut dirs: Vec<_> = roots.iter().map(|path| io_path(path)).collect();
    let mut records = Vec::new();
    let mut failures = Vec::new();
    dirs.retain(|dir| match std::fs::canonicalize(dir) {
        Ok(actual) if crate::same_path(dir, &actual) => true,
        result => {
            failures.push(UnreadableDirectory {
                path: crate::display_path(dir),
                error: result.err(),
            });
            false
        }
    });
    while let Some(dir) = dirs.pop() {
        if !current() {
            return None;
        }
        if contains(excluded, &dir) {
            continue;
        }
        match list_search_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    if contains(excluded, &entry.path) {
                        continue;
                    }
                    if entry.is_dir {
                        dirs.push(entry.path.clone());
                    }
                    records.push(LiveRecord::new(entry));
                }
            }
            Err(error) => failures.push(UnreadableDirectory {
                path: crate::display_path(&dir),
                error: Some(error),
            }),
        }
    }
    Some((records, failures))
}

pub(crate) fn refresh_path(
    path: &Path,
    roots: &[PathBuf],
    excluded: &Path,
    current: impl Fn() -> bool,
) -> Option<(Vec<LiveRecord>, Vec<UnreadableDirectory>)> {
    if roots.iter().any(|root| crate::same_path(root, path)) {
        return scan(&[path.to_owned()], excluded, current);
    }
    let mut records = Vec::new();
    let mut failures = Vec::new();
    if let Some(parent) = path.parent() {
        let io_parent = io_path(parent);
        let entries = match std::fs::canonicalize(&io_parent) {
            Ok(actual) if crate::same_path(parent, &actual) => list_search_dir(&io_parent),
            Ok(_) => return Some((records, failures)),
            Err(error) => Err(error),
        };
        match entries {
            Ok(entries) => {
                if let Some(entry) = entries
                    .into_iter()
                    .find(|item| crate::same_path(path, &item.path))
                {
                    let subtree = entry.is_dir.then(|| crate::display_path(&entry.path));
                    records.push(LiveRecord::new(entry));
                    if let Some(dir) = subtree {
                        let (children, failed) = scan(&[dir], excluded, current)?;
                        records.extend(children);
                        failures = failed;
                    }
                }
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                failures.push(UnreadableDirectory {
                    path: parent.to_owned(),
                    error: Some(error),
                });
            }
            Err(_) => {}
        }
    }
    Some((records, failures))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn sorts_all_name_matches_before_paging() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::normalize_root(temp.path()).unwrap();
        let records = (0..LIMIT + 2)
            .rev()
            .map(|index| {
                let name = format!("report{index}.txt");
                LiveRecord::new(Entry {
                    path: root.join(&name),
                    name,
                    is_dir: false,
                    size: 0,
                    modified: None,
                    created: None,
                    accessed: None,
                    attributes: 0,
                    hidden: false,
                    extension: "txt".to_owned(),
                    one_drive: None,
                    one_drive_shared: false,
                    one_drive_icons: Vec::new(),
                })
            })
            .collect();
        let catalog = Catalog::Live(records);
        let page = catalog.search(
            "report",
            NameSearchMode::FileName,
            &[root],
            LIMIT,
            Some(ResultOrder {
                column: crate::ResultColumn::Name,
                descending: false,
            }),
        );
        assert_eq!(page.total, LIMIT + 2);
        assert_eq!(page.hits.len(), 2);
        assert!(page.hits[0].path.ends_with(format!("report{LIMIT}.txt")));
        assert!(
            page.hits[1]
                .path
                .ends_with(format!("report{}.txt", LIMIT + 1))
        );
    }

    #[test]
    fn cached_results_round_trip_with_hangul_and_scope() {
        let temp = tempfile::tempdir().unwrap();
        let root = crate::normalize_root(temp.path()).unwrap();
        let documents = root.join("업무").join("문서");
        std::fs::create_dir_all(&documents).unwrap();
        std::fs::write(documents.join("주간보고서.pdf"), b"sample").unwrap();
        let cache = root.join("name-index");
        let (records, errors) = scan(std::slice::from_ref(&root), &cache, || true).unwrap();
        assert!(errors.is_empty());
        save(&cache, records, std::slice::from_ref(&root)).unwrap();
        let catalog = Catalog::load(&cache, std::slice::from_ref(&root)).unwrap();
        let hit = catalog.search(
            "ㅈㄱㅂㄱ ext:pdf;xlsx",
            NameSearchMode::FileName,
            std::slice::from_ref(&root),
            0,
            None,
        );
        assert_eq!(hit.total, 1);
        assert_eq!(hit.hits[0].path, documents.join("주간보고서.pdf"));
        let next = catalog.search(
            "ㅈㄱㅂㄱ",
            NameSearchMode::FullPath,
            std::slice::from_ref(&root),
            1,
            None,
        );
        assert_eq!(next.total, 1);
        assert!(next.hits.is_empty());
        assert!(Catalog::load(&cache, &[documents]).is_none());
    }

    #[test]
    fn name_modes_match_leaf_names_and_count_only_the_selected_type() {
        use NameSearchMode::{FileName, FolderName, FullPath};

        let temp = tempfile::tempdir().unwrap();
        let root = crate::normalize_root(temp.path()).unwrap();
        let roots = [root.clone()];
        let folder = root.join("고객자료");
        std::fs::create_dir_all(folder.join("draft")).unwrap();
        std::fs::write(folder.join("notes.txt"), b"").unwrap();
        std::fs::write(root.join("고객자료.txt"), b"").unwrap();
        let cache = root.join("name-index");
        let (records, errors) = scan(&roots, &cache, || true).unwrap();
        assert!(errors.is_empty());
        save(&cache, records, &roots).unwrap();
        let catalog = Catalog::load(&cache, &roots).unwrap();

        let files = catalog.search("ㄱㄱㅈㄹ ext:txt", FileName, &roots, 0, None);
        assert_eq!(files.total, 1);
        assert_eq!(files.hits[0].path, root.join("고객자료.txt"));
        assert!(!files.hits[0].is_dir);

        let folders = catalog.search("고객자료", FolderName, &roots, 0, None);
        assert_eq!(folders.total, 1);
        assert_eq!(folders.hits[0].path, folder);
        assert!(folders.hits[0].is_dir);
        let next = catalog.search("고객자료", FolderName, &roots, 1, None);
        assert_eq!(next.total, 1);
        assert!(next.hits.is_empty());

        assert_eq!(
            catalog.search("고객자료", FullPath, &roots, 0, None).total,
            4
        );
        assert_eq!(
            catalog
                .search("file: 고객자료", FullPath, &roots, 0, None)
                .total,
            2
        );
        assert_eq!(
            catalog
                .search("고객자료 ext:txt", FolderName, &roots, 0, None)
                .total,
            0
        );
    }

    #[test]
    #[ignore = "creates 300,000 small files in a temporary directory"]
    fn file_search_benchmark_300k() {
        let work = tempfile::tempdir().unwrap();
        let root = work.path().join("test_files");
        std::fs::create_dir(&root).unwrap();
        let root = crate::normalize_root(&root).unwrap();
        let cache = work.path().join("file-index");
        (0..300).into_par_iter().for_each(|dir| {
            let path = root.join(format!("project_{dir:03}"));
            std::fs::create_dir(&path).unwrap();
            for file in 0..1000 {
                if file < 990 {
                    std::fs::File::create(path.join(format!("주간보고서_{file:04}.bin"))).unwrap();
                } else {
                    let body = format!(
                        "주간보고서 회의 기록. Project {dir:03}. Benchmark selector_{file}. +                         한국어와 영어가 포함된 문서 검색 테스트입니다.\n"
                    ).repeat(25);
                    std::fs::write(path.join(format!("주간보고서_{file:04}.txt")), body).unwrap();
                }
            }
        });
        let roots = [root];
        let started = Instant::now();
        let (records, errors) = scan(&roots, &cache, || true).unwrap();
        let elapsed = started.elapsed();
        assert!(errors.is_empty());
        assert_eq!(records.len(), 300_300);
        eprintln!("scan 300300 entries: {elapsed:?}");
        let documents = crate::Sources {
            generation: 1,
            files: records
                .iter()
                .filter(|record| record.extension == "txt")
                .map(|record| crate::Source {
                    path: record.path(),
                    modified: record.modified,
                    size: record.size,
                    online: false,
                })
                .collect(),
            forced: Default::default(),
        };
        save(&cache, records, &roots).unwrap();
        let started = Instant::now();
        let catalog = Catalog::load(&cache, &roots).unwrap();
        eprintln!("snapshot validation and mapping: {:?}", started.elapsed());
        let mut latencies = Vec::new();
        for index in 0..110 {
            let query = format!(
                "project_{:03}\\주간보고서_{:04} ext:bin",
                index % 300,
                index
            );
            let started = Instant::now();
            let result = catalog.search(&query, NameSearchMode::FullPath, &roots, 0, None);
            assert_eq!(result.total, 1);
            if index >= 10 {
                latencies.push(started.elapsed());
            }
        }
        latencies.sort();
        eprintln!("name query p95: {:?}", latencies[94]);

        let content = work.path().join("text-index");
        let mut store = crate::content::Store::open(&content).unwrap();
        let started = Instant::now();
        store
            .update(&documents, &None, &|| true, |_, _, _| {}, || {}, |_, _| {})
            .unwrap();
        eprintln!(
            "indexed {} text documents in {:?}",
            documents.files.len(),
            started.elapsed()
        );
        let mut latencies = Vec::new();
        for index in 0..110 {
            let query = format!("benchmark selector_{}", 990 + index % 10);
            let started = Instant::now();
            let result = store.reader.search(&query, &roots, 0, false).unwrap();
            assert!(!result.hits.is_empty());
            if index >= 10 {
                latencies.push(started.elapsed());
            }
        }
        latencies.sort();
        eprintln!("content query p95: {:?}", latencies[94]);
        let bytes: u64 = documents.files.iter().map(|file| file.size).sum();
        let index_bytes: u64 = std::fs::read_dir(crate::content::index_path(&content))
            .unwrap()
            .map(|file| file.unwrap().metadata().unwrap().len())
            .sum();
        eprintln!("Tantivy index {index_bytes} bytes versus {bytes} source bytes");
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    #[test]
    fn legacy_snapshot_remains_searchable_without_creation_dates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("docs");
        let path = root.join("report.txt").to_string_lossy().into_owned();
        let record = legacy::Record {
            display_path: path.clone(),
            #[cfg(windows)]
            exact_path: None,
            lower: path.to_lowercase().replace('\\', "/"),
            initials: initials(&path.to_lowercase()),
            extension: "txt".into(),
            is_dir: false,
            size: 1,
            modified: 123,
            online: false,
        };
        let data = rkyv::to_bytes::<Error>(&legacy::Snapshot {
            version: 1,
            roots: vec![root.to_string_lossy().into_owned()],
            records: vec![record],
        })
        .unwrap();
        let snapshot = temp.path().join("names.rkyv");
        std::fs::write(&snapshot, data).unwrap();
        let catalog = Catalog::load(&snapshot, &[root.clone()]).unwrap();
        assert!(!catalog.has_creation_dates());
        assert_eq!(
            catalog
                .search("report", NameSearchMode::FileName, &[root.clone()], 0, None)
                .total,
            1
        );
        let mut count = 0;
        catalog
            .visit_research(
                "report",
                NameSearchMode::FileName,
                false,
                &[root],
                || true,
                |hit| {
                    count += 1;
                    assert_eq!(hit.metadata.created, None);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(count, 1);
    }
}
