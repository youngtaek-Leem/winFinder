use crate::{ContentHit, Location, Ocr, Preview, Results, Source, Sources, Status};
use lindera::{dictionary::load_dictionary, mode::Mode, segmenter::Segmenter};
use lindera_tantivy::tokenizer::LinderaTokenizer;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tantivy::collector::{Count, DocSetCollector, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::query::{AllQuery, BooleanQuery, Occur, Query, QueryParser, RegexQuery, TermSetQuery};
use tantivy::schema::{
    Field, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions, Value,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::{LowerCaser, RemoveLongFilter, TextAnalyzer};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term, doc};

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;
use crate::RESULT_PAGE_SIZE as LIMIT;
const BATCH: usize = 24;
const TOKENIZER: &str = "winfinder-ko";

#[derive(Clone, Copy)]
struct Fields {
    source: Field,
    scope: Field,
    path: Field,
    title: Field,
    sender: Field,
    body: Field,
    node: Field,
    attachment: Field,
}

#[derive(Clone)]
pub(crate) struct Reader {
    index: Index,
    reader: IndexReader,
    fields: Fields,
}

pub(crate) struct Store {
    pub reader: Reader,
    writer: IndexWriter,
    db: Connection,
}

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        let index_dir = index_path(directory);
        std::fs::create_dir_all(&index_dir)?;
        let mmap = MmapDirectory::open(&index_dir)?;
        let exists = Index::exists(&mmap)?;
        let (schema, _) = Fields::schema();
        let index = Index::open_or_create(mmap, schema)?;
        let reader = Reader::new(index)?;
        let writer = reader.index.writer_with_num_threads(1, 32_000_000)?;
        let db = Connection::open(directory.join("content-v1.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS source (
            path TEXT PRIMARY KEY, modified INTEGER NOT NULL, size INTEGER NOT NULL,
            state INTEGER NOT NULL
        )",
        )?;
        if !exists {
            db.execute("DELETE FROM source", [])?;
        }
        Ok(Self { reader, writer, db })
    }
}

pub(crate) fn index_path(directory: &Path) -> PathBuf {
    directory.join("content-v1")
}

impl Fields {
    fn schema() -> (Schema, Self) {
        let mut schema = Schema::builder();
        let text = search_text();
        let fields = Self {
            source: schema.add_text_field("source", STRING),
            scope: schema.add_text_field("scope", STRING),
            path: schema.add_text_field("path", STORED),
            title: schema.add_text_field("title", text.clone().set_stored()),
            sender: schema.add_text_field("sender", text.clone().set_stored()),
            body: schema.add_text_field("body", text),
            node: schema.add_u64_field("node", STORED),
            attachment: schema.add_u64_field("attachment", STORED),
        };
        (schema.build(), fields)
    }
}

pub(crate) fn register_analyzer(index: &Index) -> Result<()> {
    static ANALYZER: OnceLock<std::result::Result<TextAnalyzer, String>> = OnceLock::new();
    let tokenizer = ANALYZER
        .get_or_init(|| {
            let dictionary = load_dictionary("embedded://ko-dic").map_err(|err| err.to_string())?;
            let segmenter = Segmenter::new(Mode::Normal, dictionary, None);
            Ok(
                TextAnalyzer::builder(LinderaTokenizer::from_segmenter(segmenter))
                    .filter(RemoveLongFilter::limit(80))
                    .filter(LowerCaser)
                    .build(),
            )
        })
        .as_ref()
        .map_err(|err| io::Error::other(err.clone()))?;
    index.tokenizers().register(TOKENIZER, tokenizer.clone());
    Ok(())
}

pub(crate) fn search_text() -> TextOptions {
    TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    )
}

pub(crate) fn text_query(index: &Index, fields: Vec<Field>, input: &str) -> Result<Box<dyn Query>> {
    let mut parser = QueryParser::for_index(index, fields);
    parser.set_conjunction_by_default();
    let input = input.trim();
    let literal = input
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(input);
    let words: Vec<_> = literal.split_whitespace().collect();
    let plain = words.len() > 1
        && words.iter().all(|word| {
            !matches!(*word, "AND" | "OR" | "NOT")
                && word.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
        });
    if !plain {
        return Ok(parser.parse_query(input)?);
    }
    let mut alternatives = Vec::new();
    for separator in [" ", "", "_"] {
        alternatives.push(parser.parse_query(&format!("\"{}\"", words.join(separator)))?);
    }
    Ok(Box::new(BooleanQuery::union(alternatives)))
}

pub(crate) fn add_text_chunks(document: &mut TantivyDocument, field: Field, text: &str) {
    for chunk in text_chunks(text) {
        document.add_text(field, chunk);
    }
}

pub(crate) fn text_chunks(mut remaining: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let boundary = remaining.floor_char_boundary(remaining.len().min(32_768));
        let end = if boundary == remaining.len() {
            boundary
        } else {
            remaining[..boundary]
                .rfind(char::is_whitespace)
                .filter(|&offset| offset > 16_384)
                .map_or(boundary, |offset| {
                    offset + remaining[offset..].chars().next().unwrap().len_utf8()
                })
        };
        let (chunk, rest) = remaining.split_at(end);
        remaining = rest;
        Some(chunk)
    })
}

pub(crate) fn scope_query(roots: &[PathBuf], field: Field) -> TermSetQuery {
    TermSetQuery::new(
        crate::effective_roots(roots)
            .iter()
            .map(|root| Term::from_field_text(field, &crate::path_key(root))),
    )
}

impl Reader {
    pub fn open(directory: &Path) -> Result<Self> {
        Self::new(Index::open_in_dir(index_path(directory))?)
    }

    fn new(index: Index) -> Result<Self> {
        register_analyzer(&index)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        let (_, fields) = Fields::schema();
        Ok(Self {
            index,
            reader,
            fields,
        })
    }

    pub fn reload(&self) -> Result<()> {
        Ok(self.reader.reload()?)
    }
}

impl Store {
    pub fn update(
        &mut self,
        sources: &Sources,
        ocr: &Ocr,
        current: &dyn Fn() -> bool,
        mut progress: impl FnMut(usize, usize, usize),
        mut published: impl FnMut(),
        mut file_error: impl FnMut(&Path, &io::Error),
    ) -> Result<()> {
        let fields = self.reader.fields;
        let mut past: HashMap<String, (i64, i64, i32)> = {
            let mut statement = self
                .db
                .prepare("SELECT path, modified, size, state FROM source")?;
            statement
                .query_map([], |row| {
                    Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
                })?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut skipped = 0;
        let mut pending = Vec::new();
        let forced: HashSet<_> = sources
            .forced
            .iter()
            .map(|path| crate::path_key(path))
            .collect();
        for source in &sources.files {
            let key = crate::path_key(&source.path);
            let old = past.remove(&key);
            if source.online {
                skipped += 1;
            }
            if old.is_some_and(|(modified, size, state)| {
                modified == source.modified
                    && size == source.size as i64
                    && if source.online {
                        state == 2
                    } else {
                        state == 1 || state == 3
                    }
            }) && !forced.contains(&key)
            {
                if old.is_some_and(|(_, _, state)| state == 3) {
                    skipped += 1;
                }
                continue;
            }
            pending.push((key, source));
        }

        if !past.is_empty() && current() {
            for key in past.keys() {
                self.writer
                    .delete_term(Term::from_field_text(fields.source, key));
            }
            self.commit()?;
            let tx = self.db.transaction()?;
            for key in past.keys() {
                tx.execute("DELETE FROM source WHERE path = ?", [key])?;
            }
            tx.commit()?;
            published();
        }

        let total = pending.len();
        progress(0, total, skipped);
        let mut done = 0;
        let mut changed = Vec::new();
        for (key, source) in pending {
            if !current() {
                self.writer.rollback()?;
                return Ok(());
            }
            // A pending row survives crashes across the Tantivy/SQLite commit boundary.
            self.db.execute(
                "INSERT OR REPLACE INTO source(path, modified, size, state) VALUES (?1, ?2, ?3, 0)",
                params![key, source.modified, source.size as i64],
            )?;
            let mut state = 2;
            self.writer
                .delete_term(Term::from_field_text(fields.source, &key));
            if !source.online {
                match self.add_source(&key, source, ocr, current) {
                    Ok(partial) => {
                        state = 1;
                        skipped += partial;
                    }
                    Err(error) => {
                        self.writer
                            .delete_term(Term::from_field_text(fields.source, &key));
                        if let Some(error) = error.downcast_ref::<io::Error>() {
                            file_error(&source.path, error);
                        }
                        // Completed failures are retried when this file changes.
                        state = 3;
                        skipped += 1;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(3));
            }
            changed.push((key, state));
            done += 1;
            if !current() {
                self.writer.rollback()?;
                return Ok(());
            }
            if changed.len() >= BATCH || done == total {
                self.commit()?;
                let tx = self.db.transaction()?;
                for (key, state) in changed.drain(..) {
                    tx.execute(
                        "UPDATE source SET state = ?2 WHERE path = ?1",
                        params![key, state],
                    )?;
                }
                tx.commit()?;
                published();
                progress(done, total, skipped);
            }
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<()> {
        self.writer.commit()?;
        self.reader.reader.reload()?;
        Ok(())
    }

    fn add_source(
        &mut self,
        key: &str,
        source: &Source,
        ocr: &Ocr,
        current: &dyn Fn() -> bool,
    ) -> Result<usize> {
        let location = Location::file(source.path.clone());
        let before = crate::evidence::version(&source.path)?;
        let document = crate::evidence::file(&source.path, ocr, current)?;
        if crate::evidence::version(&source.path)? != before {
            return Err(io::Error::other("source changed during extraction").into());
        }
        let text = crate::evidence::joined(&document);
        if let Some(directory) = self.db.path().and_then(|path| Path::new(path).parent()) {
            crate::evidence::cache_write(directory, &location, before, document);
        }
        if !text.trim().is_empty() {
            let title = source
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            self.add(key, &Location::file(source.path.clone()), &title, "", &text)?;
        }
        Ok(0)
    }

    fn add(
        &self,
        key: &str,
        location: &Location,
        title: &str,
        sender: &str,
        text: &str,
    ) -> Result<()> {
        let fields = self.reader.fields;
        let path = crate::encode_path(&location.path);
        let mut document = doc!(
            fields.source => key, fields.path => path, fields.title => title,
            fields.sender => sender,
        );
        add_text_chunks(&mut document, fields.body, text);
        for parent in location.path.ancestors().skip(1) {
            document.add_text(fields.scope, crate::path_key(parent));
        }
        if let Some(node) = location.node {
            document.add_u64(fields.node, node.into());
        }
        if let Some(attachment) = location.attachment {
            document.add_u64(fields.attachment, attachment.into());
        }
        self.writer.add_document(document)?;
        Ok(())
    }
}

impl Reader {
    fn query(&self, input: &str) -> Result<Box<dyn Query>> {
        text_query(
            &self.index,
            vec![self.fields.body, self.fields.title, self.fields.sender],
            input,
        )
    }

    pub fn search(
        &self,
        input: &str,
        roots: &[PathBuf],
        offset: usize,
        collect_all: bool,
    ) -> Result<Results<ContentHit>> {
        self.search_impl(input, roots, offset, collect_all, false)
    }
    pub(crate) fn search_research(
        &self,
        input: &str,
        roots: &[PathBuf],
    ) -> Result<Results<ContentHit>> {
        self.search_impl(input, roots, 0, false, true)
    }
    fn search_impl(
        &self,
        input: &str,
        roots: &[PathBuf],
        offset: usize,
        collect_all: bool,
        allow_empty: bool,
    ) -> Result<Results<ContentHit>> {
        if (!allow_empty && input.trim().is_empty()) || roots.is_empty() {
            return Ok(Results::default());
        }
        let query: Box<dyn Query> = if input.trim().is_empty() {
            Box::new(AllQuery)
        } else {
            self.query(input)?
        };
        let scope = scope_query(roots, self.fields.scope);
        let legacy_mail = RegexQuery::from_pattern(r".*\.[pP][sS][tT]", self.fields.source)?;
        let query = BooleanQuery::new(vec![
            (Occur::Must, query),
            (Occur::Must, Box::new(scope)),
            (Occur::MustNot, Box::new(legacy_mail)),
        ]);
        let searcher = self.reader.searcher();
        let (total, docs) = if allow_empty {
            // A single immutable searcher pins the result generation for filter-before-limit.
            let total = searcher.search(&query, &Count)?;
            let docs = if total == 0 {
                Vec::new()
            } else {
                searcher
                    .search(&query, &TopDocs::with_limit(total).order_by_score())?
                    .into_iter()
                    .map(|(_, address)| address)
                    .collect()
            };
            (total, docs)
        } else if collect_all {
            let docs = searcher.search(&query, &DocSetCollector)?;
            let mut docs: Vec<_> = docs.into_iter().collect();
            docs.sort_unstable_by_key(|address| (address.segment_ord, address.doc_id));
            (docs.len(), docs)
        } else {
            let (total, docs) = searcher.search(
                &query,
                &(
                    Count,
                    TopDocs::with_limit(LIMIT)
                        .and_offset(offset)
                        .order_by_score(),
                ),
            )?;
            (
                total,
                docs.into_iter().map(|(_, address)| address).collect(),
            )
        };
        let hits = docs
            .into_iter()
            .filter_map(|address| {
                let doc = searcher.doc::<TantivyDocument>(address).ok()?;
                let path = crate::decode_path(doc.get_first(self.fields.path)?.as_str()?)?;
                let title = doc.get_first(self.fields.title)?.as_str()?.to_owned();
                let sender = doc
                    .get_first(self.fields.sender)
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_owned();
                let node = doc
                    .get_first(self.fields.node)
                    .and_then(|value| value.as_u64())
                    .map(|value| value as u32);
                let attachment = doc
                    .get_first(self.fields.attachment)
                    .and_then(|value| value.as_u64())
                    .map(|value| value as u32);
                Some(ContentHit {
                    location: Location {
                        path,
                        node,
                        attachment,
                    },
                    title,
                    sender,
                    metadata: Default::default(),
                })
            })
            .collect();
        Ok(Results { hits, total })
    }

    pub fn snippet(&self, input: &str, preview: &mut Preview) {
        let searcher = self.reader.searcher();
        let query = self.query(input).unwrap_or_else(|_| Box::new(AllQuery));
        if let Ok(mut generator) = SnippetGenerator::create(&searcher, &*query, self.fields.body) {
            generator.set_max_num_chars(800);
            let snippet = generator.snippet(&preview.text);
            if !snippet.highlighted().is_empty() {
                preview.snippet = Some((
                    snippet.fragment().to_owned(),
                    snippet.highlighted().to_vec(),
                ));
            }
        }
    }
}

pub(crate) fn report_error(status: &mut Status, error: impl std::fmt::Display) {
    status.content_error = Some(error.to_string());
    status.indexing = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_pst_is_hidden_then_removed_without_reindexing_other_documents() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("documents");
        let mut store = Store::open(temp.path()).unwrap();
        let old_mail = root.join("Archive.PST");
        let document = root.join("report.txt");
        for (path, node) in [(&old_mail, Some(33)), (&document, None)] {
            let key = crate::path_key(path);
            let location = Location {
                path: path.clone(),
                node,
                attachment: None,
            };
            store
                .add(&key, &location, "", "", "migrationfixture")
                .unwrap();
            store
                .db
                .execute("INSERT INTO source VALUES(?1,1,2,1)", [key])
                .unwrap();
        }
        store.commit().unwrap();
        let check = |reader: &Reader| {
            let result = reader
                .search("migrationfixture", std::slice::from_ref(&root), 0, false)
                .unwrap();
            assert_eq!(result.total, 1);
            assert_eq!(result.hits[0].location.path, document);
        };
        check(&store.reader);
        store
            .update(
                &Sources {
                    generation: 1,
                    files: vec![Source {
                        path: document.clone(),
                        modified: 1,
                        size: 2,
                        online: false,
                    }],
                    forced: Default::default(),
                },
                &None,
                &|| true,
                |_, _, _| {},
                || {},
                |_, _| panic!("existing document was reopened"),
            )
            .unwrap();
        check(&store.reader);
        assert_eq!(store.reader.reader.searcher().num_docs(), 1);
        assert_eq!(
            store
                .db
                .query_row("SELECT count(*) FROM source", [], |row| row
                    .get::<_, u64>(0))
                .unwrap(),
            1
        );
    }
}
