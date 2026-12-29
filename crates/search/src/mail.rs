use crate::{Location, Ocr, Results, Shared, Source, Sources, content, extract, pst};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use fs4::fs_std::FileExt;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tantivy::collector::DocSetCollector;
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, Occur, PhraseQuery, Query};
use tantivy::schema::{FAST, Field, STORED, STRING, Schema, Value};
use tantivy::tokenizer::{TextAnalyzer, Token};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term, doc};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const BATCH: usize = 128;
const SLICE: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_secs(5);
const ACTIVE: i64 = 0;
const DONE: i64 = 1;
const OFFLINE: i64 = 2;
const FAILED: i64 = 3;

#[derive(Clone, Debug)]
pub struct MailHit {
    pub location: Location,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub received: Option<i64>,
    pub sent: Option<i64>,
}

#[derive(Clone, Default, Debug)]
pub struct MailStatus {
    pub archives: usize,
    pub completed: usize,
    pub messages: usize,
    pub skipped: usize,
    pub waiting: usize,
    pub current: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone, Copy)]
struct Fields {
    archive: Field,
    identity: Field,
    scope: Field,
    path: Field,
    node: Field,
    sender: Field,
    recipient: Field,
    subject: Field,
    received: Field,
    sent: Field,
    body: Field,
    attachment: Field,
}

impl Fields {
    fn schema() -> (Schema, Self) {
        let mut builder = Schema::builder();
        let text = content::search_text();
        let fields = Self {
            archive: builder.add_text_field("archive", STRING),
            identity: builder.add_text_field("identity", STRING | FAST),
            scope: builder.add_text_field("scope", STRING),
            path: builder.add_text_field("path", STORED),
            node: builder.add_u64_field("node", STORED),
            sender: builder.add_text_field("from", text.clone().set_stored()),
            recipient: builder.add_text_field("to", text.clone().set_stored()),
            subject: builder.add_text_field("subject", text.clone().set_stored()),
            received: builder.add_i64_field("received", STORED | FAST),
            sent: builder.add_i64_field("sent", STORED | FAST),
            body: builder.add_text_field("body", text.clone()),
            attachment: builder.add_text_field("attachment", text),
        };
        (builder.build(), fields)
    }
}

#[derive(Clone)]
pub(crate) struct Reader {
    index: Index,
    reader: IndexReader,
    fields: Fields,
}

impl Reader {
    pub(crate) fn open(directory: &Path) -> Result<Self> {
        Self::new(Index::open_in_dir(directory.join("mail-v1"))?)
    }

    fn new(index: Index) -> Result<Self> {
        content::register_analyzer(&index)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            reader,
            fields: Fields::schema().1,
        })
    }

    fn query(&self, input: &str) -> Result<Box<dyn tantivy::query::Query>> {
        let f = self.fields;
        content::text_query(
            &self.index,
            vec![f.subject, f.sender, f.recipient, f.body, f.attachment],
            input,
        )
    }

    pub(crate) fn search(
        &self,
        input: &str,
        roots: &[PathBuf],
        offset: usize,
    ) -> Result<Results<MailHit>> {
        self.search_impl(input, roots, offset, false)
    }
    pub(crate) fn search_research(
        &self,
        input: &str,
        roots: &[PathBuf],
    ) -> Result<Results<MailHit>> {
        self.search_impl(input, roots, 0, true)
    }
    fn search_impl(
        &self,
        input: &str,
        roots: &[PathBuf],
        offset: usize,
        research: bool,
    ) -> Result<Results<MailHit>> {
        if (!research && input.trim().is_empty()) || roots.is_empty() {
            return Ok(Results::default());
        }
        let f = self.fields;
        let query = BooleanQuery::new(vec![
            (
                Occur::Must,
                if input.trim().is_empty() {
                    Box::new(tantivy::query::AllQuery)
                } else {
                    self.query(input)?
                },
            ),
            (Occur::Must, Box::new(content::scope_query(roots, f.scope))),
        ]);
        let searcher = self.reader.searcher();
        let matching = searcher.search(&query, &DocSetCollector)?;
        let mut ranked = Vec::new();
        let readers = searcher.segment_readers();
        let mut segments = vec![Vec::new(); readers.len()];
        for address in matching {
            segments[address.segment_ord as usize].push(address);
        }
        for (reader, matches) in readers.iter().zip(segments) {
            if matches.is_empty() {
                continue;
            }
            let fast = reader.fast_fields();
            let identities = fast
                .str("identity")?
                .ok_or_else(|| io::Error::other("메일 식별자 색인이 없습니다"))?;
            let dates = fast.i64("received")?;
            let sent = fast.i64("sent")?;
            let mut unique = HashSet::new();
            let mut id = String::new();
            for address in matches {
                let Some(ord) = identities.term_ords(address.doc_id).next() else {
                    continue;
                };
                if !unique.insert(ord) || !identities.ord_to_str(ord, &mut id)? {
                    continue;
                }
                let date = dates
                    .first(address.doc_id)
                    .or_else(|| sent.first(address.doc_id));
                ranked.push((date, id.clone(), address));
            }
        }
        // A message and its attachments can be split across segments by Tantivy.
        ranked.sort_unstable_by(|left, right| {
            right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1))
        });
        ranked.dedup_by(|left, right| left.1 == right.1);
        let total = ranked.len();
        let mut hits = Vec::new();
        for (_, _, address) in ranked.into_iter().skip(offset).take(if research {
            usize::MAX
        } else {
            crate::RESULT_PAGE_SIZE
        }) {
            let doc = searcher.doc::<TantivyDocument>(address)?;
            let raw_path = doc
                .get_first(f.path)
                .and_then(|value| value.as_str())
                .unwrap_or_default();
            let Some(path) = crate::decode_path(raw_path) else {
                continue;
            };
            let text = |field| {
                doc.get_first(field)
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            let time = |field| doc.get_first(field).and_then(|value| value.as_i64());
            hits.push(MailHit {
                location: Location {
                    path,
                    node: doc
                        .get_first(f.node)
                        .and_then(|value| value.as_u64())
                        .map(|node| node as u32),
                    attachment: None,
                },
                from: text(f.sender),
                to: text(f.recipient),
                subject: text(f.subject),
                received: time(f.received),
                sent: time(f.sent),
            });
        }
        Ok(Results { hits, total })
    }

    pub(crate) fn preview_matches(&self, input: &str) -> Result<PreviewMatches> {
        let query = self.query(input)?;
        let mut terms = HashMap::new();
        collect_preview_terms(query.as_ref(), &mut terms);
        Ok(PreviewMatches {
            fields: self.fields,
            analyzer: self.index.tokenizer_for_field(self.fields.body)?,
            terms,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum PreviewField {
    Sender,
    Recipient,
    Subject,
    Body,
    Attachment,
}

pub(crate) struct PreviewMatches {
    fields: Fields,
    analyzer: TextAnalyzer,
    terms: HashMap<Field, HashSet<Vec<String>>>,
}

fn collect_preview_terms(query: &dyn Query, terms: &mut HashMap<Field, HashSet<Vec<String>>>) {
    if let Some(boolean) = query.downcast_ref::<BooleanQuery>() {
        for (occur, clause) in boolean.clauses() {
            if *occur != Occur::MustNot {
                collect_preview_terms(clause.as_ref(), terms);
            }
        }
    } else if let Some(phrase) = query.downcast_ref::<PhraseQuery>() {
        let sequence = phrase
            .phrase_terms()
            .iter()
            .filter_map(|term| term.value().as_str().map(str::to_owned))
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>();
        if !sequence.is_empty() {
            terms.entry(phrase.field()).or_default().insert(sequence);
        }
    } else {
        query.query_terms(&mut |term, _| {
            if let Some(text) = term.value().as_str().filter(|text| !text.trim().is_empty()) {
                terms
                    .entry(term.field())
                    .or_default()
                    .insert(vec![text.to_owned()]);
            }
        });
    }
}

impl PreviewMatches {
    pub(crate) fn ranges(
        &mut self,
        field: PreviewField,
        text: &str,
        running: &dyn Fn() -> bool,
    ) -> Vec<Range<usize>> {
        let field_id = match field {
            PreviewField::Sender => self.fields.sender,
            PreviewField::Recipient => self.fields.recipient,
            PreviewField::Subject => self.fields.subject,
            PreviewField::Body => self.fields.body,
            PreviewField::Attachment => self.fields.attachment,
        };
        let Some(terms) = self.terms.get(&field_id) else {
            return Vec::new();
        };
        let mut offset = 0;
        let mut ranges = Vec::new();
        for chunk in content::text_chunks(text).take_while(|_| running()) {
            let mut stream = self.analyzer.token_stream(chunk);
            let mut tokens: Vec<Token> = Vec::new();
            while let Some(token) = stream.next() {
                if !token.text.trim().is_empty() {
                    tokens.push(token.clone());
                }
            }
            for sequence in terms {
                for window in tokens.windows(sequence.len()) {
                    if window
                        .iter()
                        .zip(sequence)
                        .all(|(token, term)| token.text == *term)
                        && window.windows(2).all(|pair| {
                            chunk
                                .get(pair[0].offset_to..pair[1].offset_from)
                                .is_some_and(|gap| gap.chars().all(char::is_whitespace))
                        })
                    {
                        let first = &window[0];
                        let last = window.last().unwrap();
                        ranges.push(offset + first.offset_from..offset + last.offset_to);
                    }
                }
            }
            offset += chunk.len();
        }
        ranges.sort_unstable_by_key(|range| (range.start, range.end));
        let mut merged: Vec<Range<usize>> = Vec::new();
        for range in ranges {
            if let Some(last) = merged.last_mut()
                && range.start < last.end
            {
                last.end = last.end.max(range.end);
            } else {
                merged.push(range);
            }
        }
        merged
    }
}

struct Store {
    reader: Reader,
    writer: IndexWriter,
    db: Connection,
    _lock: File,
}

impl Store {
    fn open(directory: &Path) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(directory.join("mail.lock"))?;
        if !lock.try_lock_exclusive()? {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "다른 winFinder에서 메일 색인을 사용 중입니다",
            )
            .into());
        }
        let path = directory.join("mail-v1");
        std::fs::create_dir_all(&path)?;
        let mmap = MmapDirectory::open(&path)?;
        let exists = Index::exists(&mmap)?;
        let reader = Reader::new(Index::open_or_create(mmap, Fields::schema().0)?)?;
        let writer = reader.index.writer_with_num_threads(1, 32_000_000)?;
        let db = Connection::open(directory.join("mail-v1.sqlite"))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS archive (
                path TEXT PRIMARY KEY, modified INTEGER NOT NULL, size INTEGER NOT NULL,
                state INTEGER NOT NULL, initialized INTEGER NOT NULL DEFAULT 0,
                processed INTEGER NOT NULL DEFAULT 0, skipped INTEGER NOT NULL DEFAULT 0,
                error TEXT
             );
             CREATE TABLE IF NOT EXISTS folder (
                archive TEXT REFERENCES archive(path) ON DELETE CASCADE,
                node INTEGER NOT NULL, done INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(archive, node)
             );
             CREATE TABLE IF NOT EXISTS message (
                archive TEXT REFERENCES archive(path) ON DELETE CASCADE,
                node INTEGER NOT NULL, done INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY(archive, node)
             );
             CREATE INDEX IF NOT EXISTS folders_pending ON folder(archive, done, node);
             CREATE INDEX IF NOT EXISTS messages_pending ON message(archive, done, node);",
        )?;
        if !exists {
            db.execute("DELETE FROM archive", [])?;
        }
        Ok(Self {
            reader,
            writer,
            db,
            _lock: lock,
        })
    }

    fn sync(&mut self, sources: &Sources) -> Result<()> {
        let mut previous: HashMap<String, (i64, i64, i64)> = {
            let mut query = self
                .db
                .prepare("SELECT path, modified, size, state FROM archive")?;
            query
                .query_map([], |row| {
                    Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
                })?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut changes = Vec::new();
        for source in &sources.files {
            let key = crate::path_key(&source.path);
            let old = previous.remove(&key);
            if old.is_some_and(|(modified, size, state)| {
                modified == source.modified
                    && size == source.size as i64
                    && (state == OFFLINE) == source.online
            }) {
                continue;
            }
            if old.is_some() {
                self.writer
                    .delete_term(Term::from_field_text(self.reader.fields.archive, &key));
            }
            changes.push((key, source));
        }
        for key in previous.keys() {
            self.writer
                .delete_term(Term::from_field_text(self.reader.fields.archive, key));
        }
        if changes.is_empty() && previous.is_empty() {
            return Ok(());
        }
        // Remove the old generation before replacing its checkpoint. Repeating this on restart is safe.
        self.commit()?;
        let db = self.db.transaction()?;
        for key in previous.keys() {
            db.execute("DELETE FROM archive WHERE path=?1", [key])?;
        }
        for (key, source) in changes {
            db.execute("DELETE FROM archive WHERE path=?1", [&key])?;
            let state = if source.online { OFFLINE } else { ACTIVE };
            db.execute(
                "INSERT INTO archive(path, modified, size, state) VALUES(?1, ?2, ?3, ?4)",
                params![key, source.modified, source.size as i64, state],
            )?;
        }
        db.commit()?;
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        self.writer.commit()?;
        self.reader.reader.reload()?;
        Ok(())
    }

    fn active(&self) -> Result<HashSet<String>> {
        let mut stmt = self.db.prepare("SELECT path FROM archive WHERE state=?1")?;
        Ok(stmt
            .query_map([ACTIVE], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn status(&self) -> Result<MailStatus> {
        Ok(self.db.query_row(
            "SELECT count(*), coalesce(sum(state=1),0), coalesce(sum(processed),0),
                    coalesce(sum(skipped + (state IN (2,3))),0),
                    (SELECT error FROM archive WHERE error IS NOT NULL ORDER BY path LIMIT 1)
                    FROM archive",
            [],
            |row| {
                Ok(MailStatus {
                    archives: row.get(0)?,
                    completed: row.get(1)?,
                    messages: row.get(2)?,
                    skipped: row.get(3)?,
                    error: row.get(4)?,
                    ..MailStatus::default()
                })
            },
        )?)
    }

    fn step(
        &mut self,
        key: &str,
        source: &Source,
        ocr: &Ocr,
        current: &dyn Fn() -> bool,
    ) -> Result<bool> {
        extract::check_running(current)?;
        let initialized: bool = self.db.query_row(
            "SELECT initialized FROM archive WHERE path=?1",
            [key],
            |row| row.get(0),
        )?;
        let pending = {
            let mut query = self.db.prepare(
                "SELECT node FROM message WHERE archive=?1 AND done=0 ORDER BY node LIMIT ?2",
            )?;
            query
                .query_map(params![key, BATCH], |row| row.get::<_, u32>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let folder = self
            .db
            .query_row(
                "SELECT node FROM folder WHERE archive=?1 AND done=0 ORDER BY node LIMIT 1",
                [key],
                |row| row.get::<_, u32>(0),
            )
            .optional()?;
        if initialized && pending.is_empty() && folder.is_none() {
            let db = self.db.transaction()?;
            db.execute(
                "UPDATE archive SET state=?2 WHERE path=?1",
                params![key, DONE],
            )?;
            db.execute("DELETE FROM folder WHERE archive=?1", [key])?;
            db.execute("DELETE FROM message WHERE archive=?1", [key])?;
            db.commit()?;
            return Ok(false);
        }

        let pst = pst::Archive::open(&source.path)?;
        check_source(source)?;
        if !initialized {
            let root = pst.root()?;
            let db = self.db.transaction()?;
            db.execute(
                "INSERT OR IGNORE INTO folder(archive,node) VALUES(?1,?2)",
                params![key, root],
            )?;
            db.execute("UPDATE archive SET initialized=1 WHERE path=?1", [key])?;
            db.commit()?;
            return Ok(false);
        }
        if pending.is_empty()
            && let Some(folder) = folder
        {
            let db = self.db.transaction()?;
            let mut add_folder =
                db.prepare("INSERT OR IGNORE INTO folder(archive,node) VALUES(?1,?2)")?;
            let mut add_mail =
                db.prepare("INSERT OR IGNORE INTO message(archive,node) VALUES(?1,?2)")?;
            let visit = pst.visit_folder(folder, current, |is_folder, node| {
                let stmt = if is_folder {
                    &mut add_folder
                } else {
                    &mut add_mail
                };
                stmt.execute(params![key, node]).map_err(io::Error::other)?;
                Ok(())
            });
            drop((add_folder, add_mail));
            if let Err(error) = visit {
                if error.kind() == io::ErrorKind::Interrupted
                    || error
                        .get_ref()
                        .is_some_and(|inner| inner.is::<rusqlite::Error>())
                {
                    return Err(error.into());
                }
                db.execute("UPDATE archive SET skipped=skipped+1 WHERE path=?1", [key])?;
            }
            db.execute(
                "UPDATE folder SET done=1 WHERE archive=?1 AND node=?2",
                params![key, folder],
            )?;
            check_source(source)?;
            db.commit()?;
            return Ok(false);
        }

        let started = Instant::now();
        let mut processed = Vec::new();
        let mut skipped = 0;
        for node in pending {
            extract::check_running(current)?;
            // Replaying a published batch replaces its previous rows, including attachment hits.
            let identity = format!("{key}\0{node}");
            self.writer.delete_term(Term::from_field_text(
                self.reader.fields.identity,
                &identity,
            ));
            match pst.message(node) {
                Ok(mail) => {
                    let headers = mail.headers();
                    let fields = self.reader.fields;
                    let mut row = doc!(
                        fields.archive => key, fields.identity => identity.as_str(),
                        fields.path => crate::encode_path(&source.path), fields.node => u64::from(node),
                        fields.subject => headers.subject, fields.sender => headers.from, fields.recipient => headers.to,
                    );
                    for parent in source.path.ancestors().skip(1) {
                        row.add_text(fields.scope, crate::path_key(parent));
                    }
                    if let Some(received) = headers.received {
                        row.add_i64(fields.received, received);
                    }
                    if let Some(sent) = headers.sent {
                        row.add_i64(fields.sent, sent);
                    }
                    let mut body = row.clone();
                    let location = Location {
                        path: source.path.clone(),
                        node: Some(node),
                        attachment: None,
                    };
                    let evidence = mail.evidence(&location, ocr, current)?;
                    content::add_text_chunks(
                        &mut body,
                        fields.body,
                        &crate::evidence::joined(&evidence),
                    );
                    if let Some(directory) =
                        self.db.path().and_then(|path| Path::new(path).parent())
                    {
                        crate::evidence::cache_write(
                            directory,
                            &location,
                            crate::evidence::Version {
                                size: source.size,
                                modified_ns: source.modified.to_string(),
                            },
                            evidence,
                        );
                    }
                    self.writer.add_document(body)?;
                    skipped +=
                        mail.visit_attachments(ocr, current, |id, name, text, document| {
                            if let Some(document) = document {
                                if let Some(directory) =
                                    self.db.path().and_then(|path| Path::new(path).parent())
                                {
                                    let location = Location {
                                        path: source.path.clone(),
                                        node: Some(node),
                                        attachment: Some(id),
                                    };
                                    crate::evidence::cache_write(
                                        directory,
                                        &location,
                                        crate::evidence::Version {
                                            size: source.size,
                                            modified_ns: source.modified.to_string(),
                                        },
                                        document.clone(),
                                    );
                                }
                            }
                            let mut child = row.clone();
                            child.add_text(fields.attachment, name);
                            content::add_text_chunks(&mut child, fields.attachment, text);
                            self.writer.add_document(child).map_err(io::Error::other)?;
                            Ok(())
                        })?;
                }
                Err(_) => skipped += 1,
            }
            processed.push(node);
            if started.elapsed() >= SLICE {
                break;
            }
        }
        extract::check_running(current)?;
        check_source(source)?;
        self.commit()?;

        let db = self.db.transaction()?;
        for node in &processed {
            db.execute(
                "UPDATE message SET done=1 WHERE archive=?1 AND node=?2",
                params![key, node],
            )?;
        }
        db.execute(
            "UPDATE archive SET processed=processed+?2, skipped=skipped+?3 WHERE path=?1",
            params![key, processed.len(), skipped],
        )?;
        db.commit()?;
        Ok(true)
    }
}

pub(crate) fn file_stamp(path: &Path) -> io::Result<(u64, i64)> {
    let metadata = std::fs::metadata(crate::io_path(path))?;
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_nanos()).ok())
        .unwrap_or(-1);
    Ok((metadata.len(), modified))
}

fn check_source(source: &Source) -> io::Result<()> {
    if file_stamp(&source.path)? != (source.size, source.modified) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "PST 파일이 변경되었습니다",
        ));
    }
    Ok(())
}

fn publish_status(
    shared: &Shared,
    mut status: MailStatus,
    waiting: usize,
    current: Option<PathBuf>,
) {
    status.waiting = waiting;
    status.current = current;
    *shared.mail_status.lock().unwrap() = status;
    shared.signal();
}

pub(crate) fn worker(shared: &Shared, directory: &Path, rx: Receiver<()>, ocr: &Ocr) {
    let mut store = None;
    let mut sources: Option<Sources> = None;
    let mut waiting: HashMap<String, Instant> = HashMap::new();
    let mut cursor = 0;
    let mut delay = None;
    while !shared.stop.load(Ordering::Relaxed) {
        let signal = match delay {
            Some(delay) => rx.recv_timeout(delay),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if signal == Err(RecvTimeoutError::Disconnected) {
            break;
        }

        let mut refresh = signal.is_ok();
        if let Some(latest) = shared.latest_mail_sources.lock().unwrap().take() {
            sources = Some(latest);
            refresh = true;
        }
        let Some(snapshot) = sources.as_ref() else {
            continue;
        };
        let running = || shared.current(snapshot.generation);
        if !running() {
            delay = None;
            continue;
        }
        if store.is_none() {
            if snapshot.files.is_empty() && !directory.join("mail-v1.sqlite").exists() {
                delay = None;
                continue;
            }
            match Store::open(directory) {
                Ok(opened) => {
                    *shared.mail_reader.write().unwrap() = Some(opened.reader.clone());
                    shared.mail_revision.fetch_add(1, Ordering::Release);
                    store = Some(opened);
                    refresh = true;
                }
                Err(error) => {
                    publish_status(
                        shared,
                        MailStatus {
                            error: Some(error.to_string()),
                            ..MailStatus::default()
                        },
                        0,
                        None,
                    );
                    delay = (!snapshot.files.is_empty()).then_some(RETRY);
                    continue;
                }
            }
        }
        let store = store.as_mut().unwrap();
        let run = (|| -> Result<Option<Duration>> {
            if refresh {
                store.sync(snapshot)?;
                shared.mail_revision.fetch_add(1, Ordering::Release);
            }
            let active = store.active()?;
            waiting.retain(|key, until| active.contains(key) && *until > Instant::now());
            let candidates = snapshot.files.len();
            let next = (0..candidates).find_map(|step| {
                let index = (cursor + step) % candidates;
                let source = &snapshot.files[index];
                let key = crate::path_key(&source.path);
                (active.contains(&key) && !waiting.contains_key(&key))
                    .then_some((index, key, source))
            });
            let Some((index, key, source)) = next else {
                publish_status(shared, store.status()?, waiting.len(), None);
                return Ok(waiting
                    .values()
                    .min()
                    .map(|until| until.saturating_duration_since(Instant::now())));
            };
            cursor = index + 1;
            publish_status(
                shared,
                store.status()?,
                waiting.len(),
                Some(source.path.clone()),
            );
            match store.step(&key, source, ocr, &running) {
                Ok(true) => {
                    shared.mail_revision.fetch_add(1, Ordering::Release);
                }
                Ok(false) => {}
                Err(error) => {
                    store.writer.rollback()?;
                    if let Some(error) = error.downcast_ref::<io::Error>() {
                        if error.get_ref().is_some_and(|cause| {
                            cause.is::<rusqlite::Error>() || cause.is::<tantivy::TantivyError>()
                        }) {
                            return Err(io::Error::other(error.to_string()).into());
                        }
                        if matches!(
                            error.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::NotFound
                        ) || matches!(error.raw_os_error(), Some(32 | 33))
                        {
                            waiting.insert(key, Instant::now() + RETRY);
                        } else {
                            shared.record_access_error(crate::Kind::File, &source.path, error);
                            store.db.execute(
                                "UPDATE archive SET state=?2,error=?3 WHERE path=?1",
                                params![
                                    key,
                                    FAILED,
                                    format!("{} · {error}", source.path.display())
                                ],
                            )?;
                        }
                    } else {
                        return Err(error);
                    }
                }
            }
            shared.signal();
            Ok(Some(Duration::from_millis(20)))
        })();
        match run {
            Ok(next) => delay = next,
            Err(error) => {
                publish_status(
                    shared,
                    MailStatus {
                        error: Some(error.to_string()),
                        ..MailStatus::default()
                    },
                    waiting.len(),
                    None,
                );
                // Retry a failed write only after a subsequent catalog event or restart.
                delay = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pst_fixture::{UnicodePstFile, UnicodePstMessage};

    fn source(path: PathBuf) -> Source {
        let meta = path.metadata().unwrap();
        Source {
            path,
            size: meta.len(),
            modified: meta
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
                .try_into()
                .unwrap(),
            online: false,
        }
    }

    fn snapshot(source: &Source) -> Sources {
        Sources {
            generation: 1,
            files: vec![source.clone()],
            forced: Default::default(),
        }
    }

    #[test]
    fn committed_batch_replay_preserves_one_copy() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("mail.pst");
        drop(
            UnicodePstFile::create(
                &file,
                &UnicodePstMessage {
                    subject: "checkpoint",
                    sender_name: "",
                    sender_email: "",
                    recipients: &[],
                    body: "cardinalcheckpoint",
                    html_body: None,
                    message_id: "<checkpoint@example.net>",
                    delivery_time: 0,
                },
            )
            .unwrap(),
        );
        let source = source(file);
        let key = crate::path_key(&source.path);
        let roots = [temp.path().to_owned()];
        let index = temp.path().join("index");
        {
            let mut store = Store::open(&index).unwrap();
            store.sync(&snapshot(&source)).unwrap();
            while !store.step(&key, &source, &None, &|| true).unwrap() {
                assert_eq!(store.status().unwrap().archives, 1);
                assert_eq!(store.status().unwrap().completed, 0);
            }
            assert_eq!(
                store
                    .reader
                    .search("cardinalcheckpoint", &roots, 0)
                    .unwrap()
                    .total,
                1
            );
            // Restore the SQLite state that precedes the completed Tantivy commit.
            store.db.execute("UPDATE message SET done=0", []).unwrap();
            store
                .db
                .execute("UPDATE archive SET processed=0", [])
                .unwrap();
        }
        let mut store = Store::open(&index).unwrap();
        store.sync(&snapshot(&source)).unwrap();
        assert!(store.step(&key, &source, &None, &|| true).unwrap());
        assert_eq!(
            store
                .reader
                .search("cardinalcheckpoint", &roots, 0)
                .unwrap()
                .total,
            1
        );
        assert_eq!(store.status().unwrap().messages, 1);
    }

    #[test]
    #[ignore = "requires an existing local Unicode PST and an isolated index destination"]
    fn benchmark_large_unicode_archive() {
        fn bytes(directory: &Path) -> u64 {
            std::fs::read_dir(directory)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    let metadata = entry.metadata().unwrap();
                    if metadata.is_dir() {
                        bytes(&entry.path())
                    } else {
                        metadata.len()
                    }
                })
                .sum()
        }

        let file = PathBuf::from(std::env::var_os("WINFINDER_PST_BENCH_FILE").unwrap());
        let directory = PathBuf::from(std::env::var_os("WINFINDER_PST_BENCH_INDEX").unwrap());
        let source = source(file);
        assert!(source.size >= 10 * 1024 * 1024 * 1024);
        assert!(matches!(
            pst::Archive::open(&source.path).unwrap(),
            pst::Archive::Unicode(_)
        ));
        let key = crate::path_key(&source.path);
        let started = Instant::now();
        let mut store = Store::open(&directory).unwrap();
        store.sync(&snapshot(&source)).unwrap();
        let initial = store.status().unwrap();
        eprintln!(
            "pid={} pst_bytes={} starting_messages={}",
            std::process::id(),
            source.size,
            initial.messages
        );

        let mut first = true;
        while store.status().unwrap().completed == 0 {
            let published = store.step(&key, &source, &None, &|| true).unwrap();
            if published && first {
                let status = store.status().unwrap();
                eprintln!(
                    "first_batch_ms={} messages={} searchable_rows={}",
                    started.elapsed().as_millis(),
                    status.messages,
                    store.reader.reader.searcher().num_docs()
                );
                first = false;
                if std::env::var_os("WINFINDER_PST_BENCH_PAUSE_AFTER_FIRST").is_some() {
                    loop {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
        }
        let status = store.status().unwrap();
        store.writer.wait_merging_threads().unwrap();
        eprintln!(
            "elapsed_ms={} messages={} skipped={} index_bytes={}",
            started.elapsed().as_millis(),
            status.messages,
            status.skipped,
            bytes(&directory)
        );
    }
}
