pub mod research;
mod evidence;
mod access_log;
mod content;
mod extract;
mod mail;
mod names;
mod pst;
mod result_order;

pub use mail::{MailHit, MailStatus};
pub use result_order::{HitMetadata, ResultColumn, ResultOrder, result_type};

pub fn supports_office_preview_search(path: &Path) -> bool {
    matches!(extract::extension(path).as_str(), "docx" | "xlsx" | "pptx")
}

pub fn extract_office_preview(path: &Path, running: &dyn Fn() -> bool) -> io::Result<String> {
    if !supports_office_preview_search(path) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "지원하지 않는 Office 형식입니다.",
        ));
    }
    extract::file(path, &None, running)
}

use access_log::{AccessLog, Kind};
use crossbeam_channel::{Receiver, Sender, bounded, select, unbounded};
use fs4::fs_std::FileExt;
use notify::{EventKind, RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use winfinder_core::fs::io_path;

const RECALL_OR_OFFLINE: u32 = 0x0040_0000 | 0x0004_0000 | 0x0000_1000;
pub const RESULT_PAGE_SIZE: usize = 2_000;
pub type Ocr =
    Option<Arc<dyn Fn(&[u8], &[usize], &dyn Fn() -> bool) -> io::Result<String> + Send + Sync>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub node: Option<u32>,
    pub attachment: Option<u32>,
}

impl Location {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            node: None,
            attachment: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NameSearchMode {
    #[default]
    FileName,
    FolderName,
    FullPath,
}

#[derive(Clone)]
pub struct FileHit {
    pub path: PathBuf,
    pub is_dir: bool,
    pub metadata: HitMetadata,
}

#[derive(Clone)]
pub struct ContentHit {
    pub location: Location,
    pub title: String,
    pub sender: String,
    pub metadata: HitMetadata,
}

#[derive(Default)]
pub struct Preview {
    pub text: String,
    pub snippet: Option<(String, Vec<std::ops::Range<usize>>)>,
    pub attachments: Vec<(u32, String)>,
    pub highlights: Vec<std::ops::Range<usize>>,
    pub attachment_highlights: std::collections::BTreeMap<u32, Vec<std::ops::Range<usize>>>,
}

pub struct Results<T> {
    pub hits: Vec<T>,
    pub total: usize,
}

impl<T> Results<T> {
    fn page(&mut self, offset: usize) {
        self.hits.drain(..offset.min(self.hits.len()));
        self.hits.truncate(RESULT_PAGE_SIZE);
    }
}

impl<T> Default for Results<T> {
    fn default() -> Self {
        Self {
            hits: Vec::new(),
            total: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub scanning: bool,
    pub entries: usize,
    pub unreadable: usize,
    pub watch_error: Option<String>,
    pub access_log_error: Option<String>,
    pub indexing: bool,
    pub done: usize,
    pub pending: usize,
    pub skipped: usize,
    pub content_error: Option<String>,
}

pub enum Event {
    Files(u64, u64, Results<FileHit>),
    Content(u64, u64, Result<Results<ContentHit>, String>),
    Mail(u64, u64, Result<Results<MailHit>, String>),
    Preview(u64, u64, Result<Preview, String>),
    Saved(Result<(), String>),
}

struct Scope {
    generation: u64,
    roots: Vec<PathBuf>,
}

#[derive(Clone)]
struct Source {
    path: PathBuf,
    modified: i64,
    size: u64,
    online: bool,
}

struct Sources {
    generation: u64,
    files: Vec<Source>,
    forced: BTreeSet<PathBuf>,
}

enum PreviewRequest {
    Preview(u64, u64, Location, String),
    Save(Location, u32, PathBuf),
}

struct Shared {
    scope: RwLock<Scope>,
    generation: AtomicU64,
    scan_revision: AtomicU64,
    content_revision: AtomicU64,
    mail_revision: AtomicU64,
    preview_request: AtomicU64,
    catalog: RwLock<names::Catalog>,
    reader: RwLock<Option<content::Reader>>,
    status: Mutex<Status>,
    latest_sources: Mutex<Option<Sources>>,
    latest_mail_sources: Mutex<Option<Sources>>,
    mail_reader: RwLock<Option<mail::Reader>>,
    mail_status: Mutex<MailStatus>,
    access_log: Option<AccessLog>,
    stop: AtomicBool,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn current(&self, generation: u64) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.generation.load(Ordering::Acquire) == generation
    }

    fn signal(&self) {
        (self.wake)();
    }

    fn record_access_error(&self, kind: Kind, path: &Path, error: &io::Error) {
        if let Some(log) = &self.access_log
            && let Err(error) = log.record(kind, path, error)
        {
            self.status.lock().unwrap().access_log_error = Some(error.to_string());
            self.signal();
        }
    }

    fn record_unreadable(&self, failure: names::UnreadableDirectory) -> PathBuf {
        if let Some(error) = &failure.error {
            self.record_access_error(Kind::Directory, &failure.path, error);
        }
        failure.path
    }

    fn allowed(&self, path: &Path) -> bool {
        self.scope
            .read()
            .unwrap()
            .roots
            .iter()
            .any(|root| contains(root, path))
    }
}

pub struct Search {
    shared: Arc<Shared>,
    files: Sender<QueryRequest<(String, NameSearchMode)>>,
    content: Sender<QueryRequest>,
    mail: Sender<QueryRequest>,
    preview: Sender<PreviewRequest>,
    scope_changed: Sender<()>,
    events: Receiver<Event>,
}

struct QueryRequest<T = String> {
    generation: u64,
    id: u64,
    input: T,
    offset: usize,
    order: Option<ResultOrder>,
}

impl Search {
    pub fn new(
        directory: PathBuf,
        roots: Vec<PathBuf>,
        ocr: Ocr,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::start(directory, roots, ocr, wake, true)
    }

    pub fn read_only(
        directory: PathBuf,
        roots: Vec<PathBuf>,
        ocr: Ocr,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self::start(directory, roots, ocr, wake, false)
    }

    fn start(
        directory: PathBuf,
        roots: Vec<PathBuf>,
        ocr: Ocr,
        wake: impl Fn() + Send + Sync + 'static,
        writable: bool,
    ) -> Self {
        let shared = Arc::new(Shared {
            scope: RwLock::new(Scope {
                generation: 1,
                roots,
            }),
            generation: AtomicU64::new(1),
            scan_revision: AtomicU64::new(0),
            content_revision: AtomicU64::new(0),
            mail_revision: AtomicU64::new(0),
            preview_request: AtomicU64::new(0),
            catalog: RwLock::new(names::Catalog::Live(Vec::new())),
            reader: RwLock::new(None),
            status: Mutex::new(Status::default()),
            latest_sources: Mutex::new(None),
            latest_mail_sources: Mutex::new(None),
            mail_reader: RwLock::new(None),
            mail_status: Mutex::new(MailStatus::default()),
            access_log: writable.then(|| AccessLog::new(directory.clone())),
            stop: AtomicBool::new(false),
            wake: Arc::new(wake),
        });
        let (scope_changed, scope_rx) = bounded(1);
        let (sources_tx, sources_rx) = bounded(1);
        let (mail_sources_tx, mail_sources_rx) = bounded(1);
        let (mail, mail_rx) = unbounded::<QueryRequest>();
        let (files, files_rx) = unbounded::<QueryRequest<(String, NameSearchMode)>>();
        let (content, content_rx) = unbounded::<QueryRequest>();
        let (preview, preview_rx) = unbounded();
        let (events_tx, events) = unbounded();
        {
            let shared = shared.clone();
            let directory = directory.clone();
            std::thread::spawn(move || {
                catalog_worker(
                    &shared,
                    &directory,
                    scope_rx,
                    sources_tx,
                    mail_sources_tx,
                    writable,
                )
            });
        }
        if writable {
            let shared = shared.clone();
            let ocr = ocr.clone();
            let directory = directory.clone();
            std::thread::spawn(move || mail::worker(&shared, &directory, mail_sources_rx, &ocr));
        }
        {
            let shared = shared.clone();
            let ocr = ocr.clone();
            let directory = directory.clone();
            std::thread::spawn(move || {
                indexing_worker(&shared, &directory, sources_rx, &ocr, writable)
            });
        }
        {
            let shared = shared.clone();
            let events = events_tx.clone();
            std::thread::spawn(move || {
                request_worker(files_rx, &shared, &events, |request| {
                    let (input, mode) = request.input;
                    let roots = shared.scope.read().unwrap().roots.clone();
                    let results = shared.catalog.read().unwrap().search(
                        &input,
                        mode,
                        &roots,
                        request.offset,
                        request.order,
                    );
                    Event::Files(request.generation, request.id, results)
                })
            });
        }
        {
            let shared = shared.clone();
            let events = events_tx.clone();
            std::thread::spawn(move || {
                request_worker(content_rx, &shared, &events, |request| {
                    let roots = shared.scope.read().unwrap().roots.clone();
                    let reader = shared.reader.read().unwrap().clone();
                    let results = reader
                        .map_or_else(
                            || Ok(Results::default()),
                            |reader| {
                                reader.search(
                                    &request.input,
                                    &roots,
                                    request.offset,
                                    request.order.is_some(),
                                )
                            },
                        )
                        .map(|mut results| {
                            shared
                                .catalog
                                .read()
                                .unwrap()
                                .fill_content_metadata(&mut results.hits);
                            if let Some(order) = request.order {
                                order.content(&mut results.hits);
                                results.page(request.offset);
                            }
                            results
                        })
                        .map_err(|err| err.to_string());
                    Event::Content(request.generation, request.id, results)
                })
            });
        }
        {
            let shared = shared.clone();
            let directory = directory.clone();
            let events = events_tx.clone();
            std::thread::spawn(move || {
                request_worker(mail_rx, &shared, &events, |request| {
                    let roots = shared.scope.read().unwrap().roots.clone();
                    let reader = shared.mail_reader.read().unwrap().clone();
                    let results = match reader {
                        Some(reader) => reader.search(&request.input, &roots, request.offset),
                        None if directory.join("mail-v1").join("meta.json").is_file() => {
                            mail::Reader::open(&directory).and_then(|reader| {
                                reader.search(&request.input, &roots, request.offset)
                            })
                        }
                        None => Ok(Results::default()),
                    };
                    Event::Mail(
                        request.generation,
                        request.id,
                        results.map_err(|err| err.to_string()),
                    )
                })
            });
        }
        {
            let shared = shared.clone();
            std::thread::spawn(move || {
                preview_worker(&shared, &directory, preview_rx, &events_tx, &ocr)
            });
        }
        Self {
            shared,
            files,
            content,
            mail,
            preview,
            scope_changed,
            events,
        }
    }

    pub fn set_roots(&self, roots: Vec<PathBuf>) {
        let mut scope = self.shared.scope.write().unwrap();
        scope.generation += 1;
        scope.roots = roots;
        self.shared
            .generation
            .store(scope.generation, Ordering::Release);
        let _ = self.scope_changed.try_send(());
    }

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    pub fn revisions(&self) -> [u64; 2] {
        [
            self.shared.scan_revision.load(Ordering::Acquire),
            self.shared.content_revision.load(Ordering::Acquire),
        ]
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    pub fn query_files(&self, id: u64, input: String, offset: usize) {
        self.query_files_ordered(id, input, offset, None);
    }

    pub fn query_files_ordered(
        &self,
        id: u64,
        input: String,
        offset: usize,
        order: Option<ResultOrder>,
    ) {
        self.query_names_ordered(id, input, NameSearchMode::FullPath, offset, order);
    }

    pub fn query_names_ordered(
        &self,
        id: u64,
        input: String,
        mode: NameSearchMode,
        offset: usize,
        order: Option<ResultOrder>,
    ) {
        let _ = self.files.send(QueryRequest {
            generation: self.generation(),
            id,
            input: (input, mode),
            offset,
            order,
        });
    }

    pub fn query_content(&self, id: u64, input: String, offset: usize) {
        self.query_content_ordered(id, input, offset, None);
    }

    pub fn query_content_ordered(
        &self,
        id: u64,
        input: String,
        offset: usize,
        order: Option<ResultOrder>,
    ) {
        let _ = self.content.send(QueryRequest {
            generation: self.generation(),
            id,
            input,
            offset,
            order,
        });
    }

    pub fn query_mail(&self, id: u64, input: String, offset: usize) {
        let _ = self.mail.send(QueryRequest {
            generation: self.generation(),
            id,
            input,
            offset,
            order: None,
        });
    }

    pub fn mail_revision(&self) -> u64 {
        self.shared.mail_revision.load(Ordering::Acquire)
    }

    pub fn mail_status(&self) -> MailStatus {
        self.shared.mail_status.lock().unwrap().clone()
    }

    pub fn preview(&self, id: u64, location: Location, query: String) {
        self.cancel_preview(id);
        let _ = self.preview.send(PreviewRequest::Preview(
            self.generation(),
            id,
            location,
            query,
        ));
    }

    pub fn cancel_preview(&self, id: u64) {
        self.shared.preview_request.store(id, Ordering::Release);
    }

    pub fn save_attachment(&self, location: Location, id: u32, destination: PathBuf) {
        let _ = self
            .preview
            .send(PreviewRequest::Save(location, id, destination));
    }

    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let _ = self.scope_changed.try_send(());
    }
}

fn request_worker<T>(
    rx: Receiver<QueryRequest<T>>,
    shared: &Shared,
    events: &Sender<Event>,
    run: impl Fn(QueryRequest<T>) -> Event,
) {
    while let Ok(mut next) = rx.recv() {
        while let Ok(latest) = rx.try_recv() {
            next = latest;
        }
        if shared.current(next.generation) {
            let event = run(next);
            let _ = events.send(event);
            shared.signal();
        }
    }
}

fn preview_worker(
    shared: &Shared,
    directory: &Path,
    rx: Receiver<PreviewRequest>,
    events: &Sender<Event>,
    ocr: &Ocr,
) {
    while let Ok(request) = rx.recv() {
        let event = match request {
            PreviewRequest::Preview(generation, id, location, query) => {
                let running = || {
                    shared.current(generation)
                        && shared.preview_request.load(Ordering::Acquire) == id
                };
                if !running() {
                    continue;
                }
                if !shared.allowed(&location.path) {
                    let _ = events.send(Event::Preview(
                        generation,
                        id,
                        Err("검색 범위가 변경되었습니다".to_owned()),
                    ));
                    shared.signal();
                    continue;
                }
                let result = if location.node.is_some() {
                    let reader = shared.mail_reader.read().unwrap().clone();
                    let mut matches = reader
                        .or_else(|| mail::Reader::open(directory).ok())
                        .and_then(|reader| reader.preview_matches(&query).ok());
                    pst::preview(&location, ocr, &running, |field, text| {
                        matches
                            .as_mut()
                            .map_or_else(Vec::new, |matches| matches.ranges(field, text, &running))
                    })
                } else {
                    extract::file(&location.path, ocr, &running).map(|text| {
                        let mut preview = Preview {
                            text,
                            ..Preview::default()
                        };
                        if let Some(reader) = shared.reader.read().unwrap().clone() {
                            reader.snippet(&query, &mut preview);
                        }
                        preview
                    })
                };
                if !running() {
                    continue;
                }
                Event::Preview(generation, id, result.map_err(|err| err.to_string()))
            }
            PreviewRequest::Save(location, id, destination) => {
                let result = if shared.allowed(&location.path) {
                    pst::save(&location, id, &destination)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "검색 범위가 변경되었습니다",
                    ))
                };
                Event::Saved(result.map_err(|err| err.to_string()))
            }
        };
        let _ = events.send(event);
        shared.signal();
    }
}

fn catalog_worker(
    shared: &Shared,
    directory: &Path,
    scope_rx: Receiver<()>,
    sources_tx: Sender<()>,
    mail_sources_tx: Sender<()>,
    writable: bool,
) {
    let snapshot = directory.join("names.rkyv");
    let (watch_tx, watch_rx) = bounded::<notify::Result<notify::Event>>(4096);
    let overflow = Arc::new(AtomicBool::new(false));
    let event_overflow = overflow.clone();
    let mut watcher = notify::recommended_watcher(move |event| {
        if watch_tx.try_send(event).is_err() {
            event_overflow.store(true, Ordering::Relaxed);
        }
    });
    let mut watching = BTreeSet::<PathBuf>::new();
    let mut unreadable = BTreeSet::<PathBuf>::new();
    let mut first = true;
    let mut scan_generation = 0;
    let mut recalculate = true;
    let mut changed = BTreeSet::<PathBuf>::new();
    let mut snapshot_due = None;
    while !shared.stop.load(Ordering::Relaxed) {
        let (generation, roots) = {
            let scope = shared.scope.read().unwrap();
            (scope.generation, scope.roots.clone())
        };
        let effective = effective_roots(&roots);
        let running = || shared.current(generation);
        let scope_changed = scan_generation != generation;
        recalculate |= scope_changed;
        changed.retain(|path| effective.iter().any(|root| contains(root, path)));
        if recalculate {
            scan_generation = generation;
            shared.status.lock().unwrap().scanning = scope_changed && !effective.is_empty();
            shared.signal();
            if let Ok(watcher) = &mut watcher {
                for path in std::mem::take(&mut watching) {
                    let _ = watcher.unwatch(&io_path(&path));
                }
            }
            shared.status.lock().unwrap().watch_error =
                attach_watches(&mut watcher, &mut watching, &effective);
            if first && let Some(cache) = names::Catalog::load(&snapshot, &roots) {
                shared.status.lock().unwrap().entries = cache.len();
                *shared.catalog.write().unwrap() = cache;
                shared.scan_revision.fetch_add(1, Ordering::Release);
                shared.signal();
            }
            first = false;
            if let Some((records, failed)) = names::scan(&effective, directory, running) {
                unreadable = failed
                    .into_iter()
                    .map(|err| shared.record_unreadable(err))
                    .collect();
                let mut catalog = shared.catalog.write().unwrap();
                *catalog = names::Catalog::Live(records);
                drop(catalog);
                publish_catalog(
                    shared,
                    generation,
                    unreadable.len(),
                    std::mem::take(&mut changed),
                    &sources_tx,
                    &mail_sources_tx,
                );
                if !roots.is_empty() || snapshot.exists() {
                    snapshot_due = Some(Instant::now());
                }
            }
            recalculate = false;
        } else if !changed.is_empty() {
            let forced = std::mem::take(&mut changed);
            let paths = effective_roots(&forced.iter().cloned().collect::<Vec<_>>());
            let mut refreshed = false;
            // Prepare changed subtrees without holding the query lock.
            for path in &paths {
                if !running() {
                    break;
                }
                let Some((replacement, failures)) =
                    names::refresh_path(path, &effective, directory, running)
                else {
                    break;
                };
                unreadable.retain(|failed| !contains(path, failed));
                unreadable.extend(
                    failures
                        .into_iter()
                        .map(|err| shared.record_unreadable(err)),
                );
                if let names::Catalog::Live(records) = &mut *shared.catalog.write().unwrap() {
                    records.retain(|item| !contains(path, &item.path()));
                    records.extend(replacement);
                    refreshed = true;
                }
            }
            if running() && refreshed {
                publish_catalog(
                    shared,
                    generation,
                    unreadable.len(),
                    forced,
                    &sources_tx,
                    &mail_sources_tx,
                );
                snapshot_due = Some(Instant::now() + Duration::from_secs(2));
            }
        }
        if writable && snapshot_due.is_some_and(|due| due <= Instant::now()) && running() {
            save_snapshot(shared, directory, &snapshot, &roots);
            snapshot_due = None;
        }
        select! {
            recv(scope_rx) -> message => {
                if message.is_err() { break; }
                recalculate |= !running();
            }
            recv(watch_rx) -> event => {
                if let Ok(event) = event {
                    let start = Instant::now();
                    apply_watch(event, directory, &mut recalculate, &mut changed);
                    while start.elapsed() < Duration::from_millis(150) {
                        let Ok(event) = watch_rx.recv_timeout(Duration::from_millis(35)) else { break; };
                        apply_watch(event, directory, &mut recalculate, &mut changed);
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            default(Duration::from_millis(400)) => {}
        }
        if overflow.swap(false, Ordering::Relaxed) {
            recalculate = true;
        }
    }
}

fn attach_watches(
    watcher: &mut notify::Result<notify::RecommendedWatcher>,
    watching: &mut BTreeSet<PathBuf>,
    roots: &[PathBuf],
) -> Option<String> {
    if roots.is_empty() {
        return None;
    }
    let watcher = match watcher {
        Ok(watcher) => watcher,
        Err(err) => return Some(err.to_string()),
    };
    let mut error = None;
    for root in roots {
        match watcher.watch(&io_path(root), RecursiveMode::Recursive) {
            Ok(()) => {
                watching.insert(root.clone());
            }
            Err(err) => error = Some(err.to_string()),
        }
    }
    error
}

fn apply_watch(
    event: notify::Result<notify::Event>,
    directory: &Path,
    rescan: &mut bool,
    changed: &mut BTreeSet<PathBuf>,
) {
    match event {
        Ok(event) if event.need_rescan() => *rescan = true,
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
        Ok(event) => {
            changed.extend(
                event
                    .paths
                    .iter()
                    .map(|path| display_path(path))
                    .filter(|path| !contains(directory, path)),
            );
        }
        Err(_) => *rescan = true,
    }
}

fn publish_catalog(
    shared: &Shared,
    generation: u64,
    failed: usize,
    forced: BTreeSet<PathBuf>,
    tx: &Sender<()>,
    mail_tx: &Sender<()>,
) {
    let catalog = shared.catalog.read().unwrap();
    let mut status = shared.status.lock().unwrap();
    status.entries = catalog.len();
    status.unreadable = failed;
    status.scanning = false;
    drop(status);
    shared.scan_revision.fetch_add(1, Ordering::Release);
    shared.signal();
    let names::Catalog::Live(records) = &*catalog else {
        return;
    };
    let (mut archives, files): (Vec<_>, Vec<_>) = records
        .iter()
        .filter(|entry| !entry.is_dir)
        .filter_map(|entry| {
            let path = entry.path();
            extract::supported(&path).then_some(Source {
                path,
                modified: entry.modified,
                size: entry.size,
                online: entry.online,
            })
        })
        .partition(|source| extract::extension(&source.path) == "pst");
    for archive in &mut archives {
        if !archive.online
            && let Ok((size, modified)) = mail::file_stamp(&archive.path)
        {
            archive.size = size;
            archive.modified = modified;
        }
    }
    *shared.latest_mail_sources.lock().unwrap() = Some(Sources {
        generation,
        files: archives,
        forced: BTreeSet::new(),
    });
    let _ = mail_tx.try_send(());
    let mut sources = shared.latest_sources.lock().unwrap();
    let mut forced = forced;
    if let Some(past) = &*sources
        && past.generation == generation
    {
        forced.extend(past.forced.iter().cloned());
    }
    *sources = Some(Sources {
        generation,
        files,
        forced,
    });
    let _ = tx.try_send(());
}

fn save_snapshot(shared: &Shared, directory: &Path, snapshot: &Path, roots: &[PathBuf]) {
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let Ok(lock) = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("names.lock"))
    else {
        return;
    };
    if !matches!(lock.try_lock_exclusive(), Ok(true)) {
        return;
    }
    let records = {
        let catalog = shared.catalog.read().unwrap();
        let names::Catalog::Live(records) = &*catalog else {
            return;
        };
        records.clone()
    };
    let _ = names::save(snapshot, records, roots);
}

fn indexing_worker(shared: &Shared, directory: &Path, rx: Receiver<()>, ocr: &Ocr, writable: bool) {
    let mut store = None;
    let mut write_lock = None;
    while rx.recv().is_ok() && !shared.stop.load(Ordering::Relaxed) {
        let Some(sources) = shared.latest_sources.lock().unwrap().take() else {
            continue;
        };
        let running = || shared.current(sources.generation);
        if !running() {
            continue;
        }
        if !writable {
            reload_existing_content(shared, directory);
            continue;
        }
        if store.is_none() {
            if sources.files.is_empty() && !content::index_path(directory).exists() {
                continue;
            }
            match open_store(directory) {
                Ok((lock, index)) => {
                    write_lock = Some(lock);
                    *shared.reader.write().unwrap() = Some(index.reader.clone());
                    store = Some(index);
                    shared.content_revision.fetch_add(1, Ordering::Release);
                }
                Err(err) => {
                    if err
                        .downcast_ref::<io::Error>()
                        .is_some_and(|err| err.kind() == io::ErrorKind::WouldBlock)
                    {
                        reload_existing_content(shared, directory);
                    } else {
                        content::report_error(&mut shared.status.lock().unwrap(), err);
                    }
                    shared.signal();
                    continue;
                }
            }
        }
        let index = store.as_mut().unwrap();
        let update = index.update(
            &sources,
            ocr,
            &running,
            |done, total, skipped| {
                let mut status = shared.status.lock().unwrap();
                status.content_error = None;
                status.indexing = done < total;
                status.done = done;
                status.pending = total;
                status.skipped = skipped;
                drop(status);
                shared.signal();
            },
            || {
                shared.content_revision.fetch_add(1, Ordering::Release);
                shared.signal();
            },
            |path, error| shared.record_access_error(Kind::File, path, error),
        );
        if let Err(err) = update {
            content::report_error(&mut shared.status.lock().unwrap(), err);
            store = None;
            write_lock = None;
            *shared.reader.write().unwrap() = None;
            shared.content_revision.fetch_add(1, Ordering::Release);
            shared.signal();
        }
    }
    drop(store);
    drop(write_lock);
}

fn reload_existing_content(shared: &Shared, directory: &Path) {
    let mut slot = shared.reader.write().unwrap();
    let updated = if let Some(reader) = slot.as_ref() {
        reader.reload().is_ok()
    } else if let Ok(reader) = content::Reader::open(directory) {
        *slot = Some(reader);
        true
    } else {
        false
    };
    drop(slot);
    if updated {
        shared.content_revision.fetch_add(1, Ordering::Release);
        shared.signal();
    }
}

fn open_store(
    directory: &Path,
) -> Result<(std::fs::File, content::Store), Box<dyn std::error::Error + Send + Sync>> {
    std::fs::create_dir_all(directory)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(directory.join("content.lock"))?;
    if !lock.try_lock_exclusive()? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "다른 winFinder 창에서 문서 색인을 사용 중입니다",
        )
        .into());
    }
    Ok((lock, content::Store::open(directory)?))
}

pub fn normalize_root(path: &Path) -> io::Result<PathBuf> {
    let path = std::fs::canonicalize(io_path(path))?;
    if !path.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "폴더를 선택하세요",
        ));
    }
    Ok(display_path(&path))
}

pub fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        path_key(left) == path_key(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

pub fn contains(scope: &Path, path: &Path) -> bool {
    if path.starts_with(scope) {
        return true;
    }
    #[cfg(windows)]
    {
        if let (Some(prefix), Some(path)) = (scope.to_str(), path.to_str())
            && !prefix.starts_with(r"\\?\")
            && !path.starts_with(r"\\?\")
        {
            let prefix = prefix.trim_end_matches(['\\', '/']);
            if let Some(in_path) = path.get(..prefix.len())
                && prefix.bytes().zip(in_path.bytes()).all(|(left, right)| {
                    left.eq_ignore_ascii_case(&right)
                        || (matches!(left, b'/' | b'\\') && matches!(right, b'/' | b'\\'))
                })
            {
                return path.len() == prefix.len()
                    || matches!(path.as_bytes().get(prefix.len()), Some(b'/' | b'\\'));
            }
            if prefix.is_ascii() && path.is_ascii() {
                return false;
            }
        }
        let key = path_key(path);
        let root = path_key(scope);
        key.strip_prefix(&root)
            .is_some_and(|rest| rest.is_empty() || root.ends_with('/') || rest.starts_with('/'))
    }
    #[cfg(not(windows))]
    false
}

fn effective_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut sorted: Vec<_> = roots.to_vec();
    sorted.sort_by_key(|path| path.components().count());
    let mut effective = Vec::<PathBuf>::new();
    for root in sorted {
        if !effective.iter().any(|ancestor| contains(ancestor, &root)) {
            effective.push(root);
        }
    }
    effective
}

fn path_key(path: &Path) -> String {
    let text = encode_path(&display_path(path));
    #[cfg(windows)]
    {
        text.to_lowercase().replace('\\', "/")
    }
    #[cfg(not(windows))]
    {
        text
    }
}

fn encode_path(path: &Path) -> String {
    // Escape a literal percent as well, so a native path always has one unambiguous key.
    if let Some(path) = path.to_str() {
        return path.replace('%', "%25");
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        char::decode_utf16(path.as_os_str().encode_wide())
            .map(|ch| match ch {
                Ok('%') => "%25".into(),
                Ok(ch) => ch.to_string(),
                Err(err) => format!("%u{:04x}", err.unpaired_surrogate()),
            })
            .collect()
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str()
            .as_bytes()
            .iter()
            .map(|&byte| {
                if byte.is_ascii() && byte != b'%' {
                    char::from(byte).to_string()
                } else {
                    format!("%{byte:02x}")
                }
            })
            .collect()
    }
}

fn decode_path(path: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut wide = Vec::new();
        for (index, part) in path.split('%').enumerate() {
            if index == 0 {
                wide.extend(part.encode_utf16());
            } else if let Some(rest) = part.strip_prefix("25") {
                wide.push(u16::from(b'%'));
                wide.extend(rest.encode_utf16());
            } else {
                let code = part.strip_prefix('u')?;
                wide.push(u16::from_str_radix(code.get(..4)?, 16).ok()?);
                wide.extend(code.get(4..)?.encode_utf16());
            }
        }
        Some(PathBuf::from(OsString::from_wide(&wide)))
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = Vec::new();
        for (index, part) in path.split('%').enumerate() {
            if index == 0 {
                bytes.extend_from_slice(part.as_bytes());
            } else {
                bytes.push(u8::from_str_radix(part.get(..2)?, 16).ok()?);
                bytes.extend_from_slice(part.get(2..)?.as_bytes());
            }
        }
        Some(PathBuf::from(OsString::from_vec(bytes)))
    }
}

pub(crate) fn display_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if path.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
        let prefix: Vec<_> = r"\\?\UNC\".encode_utf16().collect();
        if wide.starts_with(&prefix) {
            wide.splice(..prefix.len(), [92, 92]);
            return PathBuf::from(OsString::from_wide(&wide));
        }
        let prefix: Vec<_> = r"\\?\".encode_utf16().collect();
        if wide.starts_with(&prefix) && wide.get(5) == Some(&58) {
            return PathBuf::from(OsString::from_wide(&wide[4..]));
        }
    }
    path.to_owned()
}
