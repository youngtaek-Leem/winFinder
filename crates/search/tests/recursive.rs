use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use winfinder_search::{
    Event, Location, NameSearchMode, ResultColumn, ResultOrder, Search, normalize_root,
};

static NEXT_QUERY: AtomicU64 = AtomicU64::new(1);

#[test]
fn content_sort_uses_source_dates_before_paging() {
    use std::time::UNIX_EPOCH;

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("documents");
    std::fs::create_dir(&root).unwrap();
    for (name, seconds) in [
        ("a.txt", 1_700_000_020),
        ("b.txt", 1_700_000_010),
        ("c.txt", 1_700_000_000),
    ] {
        let mut file = std::fs::File::create(root.join(name)).unwrap();
        file.write_all(b"sharedfixturekeyword").unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    let search = Search::new(
        work.path().join("index"),
        vec![normalize_root(&root).unwrap()],
        None,
        || {},
    );
    assert!(eventually(
        || content(&search, "sharedfixturekeyword").len() == 3,
        "fixture index"
    ));
    let id = query_id();
    search.query_content_ordered(
        id,
        "sharedfixturekeyword".to_owned(),
        1,
        Some(ResultOrder {
            column: ResultColumn::Modified,
            descending: false,
        }),
    );
    let sorted = event(&search, |event| match event {
        Event::Content(_, request, results) if request == id => Some(results.unwrap()),
        _ => None,
    });
    assert_eq!(sorted.total, 3);
    assert_eq!(sorted.hits.len(), 2);
    assert!(sorted.hits[0].location.path.ends_with("b.txt"));
    assert!(sorted.hits[1].location.path.ends_with("a.txt"));
    assert_eq!(
        sorted.hits[0].metadata.modified,
        Some(1_700_000_010_000_000_000)
    );
}

#[test]
fn unavailable_root_does_not_trigger_periodic_refresh() {
    let work = tempfile::tempdir().unwrap();
    let healthy = work.path().join("healthy");
    let missing = work.path().join("offline");
    std::fs::create_dir(&healthy).unwrap();
    std::fs::write(healthy.join("before.txt"), "initial content").unwrap();
    let roots = vec![normalize_root(&healthy).unwrap(), missing.clone()];
    let search = Search::read_only(work.path().join("index"), roots, None, || {});

    assert!(eventually(
        || search.status().unreadable == 1 && search.revisions()[0] > 0,
        "initial scan reports the missing root"
    ));
    assert_eq!(search.status().entries, 1);
    let initial_revision = search.revisions()[0];
    std::fs::create_dir(&missing).unwrap();
    std::fs::write(missing.join("recovered.txt"), "back online").unwrap();
    // Cover the old 30-second scheduled scan.
    std::thread::sleep(Duration::from_secs(31));
    assert_eq!(search.revisions()[0], initial_revision);
    assert!(!search.status().scanning);

    std::fs::write(healthy.join("added.txt"), "a watcher change").unwrap();
    assert!(eventually(
        || search.status().entries == 2,
        "registered root continues tracking filesystem changes"
    ));
    assert_eq!(search.status().unreadable, 1);
    assert!(!search.status().scanning);
}

#[cfg(windows)]
#[test]
fn locked_file_is_logged_and_reindexed_only_after_its_own_change() {
    use std::os::windows::fs::OpenOptionsExt;

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("documents");
    let index = work.path().join("index");
    std::fs::create_dir(&root).unwrap();
    let root = normalize_root(&root).unwrap();
    let file = root.join("잠긴 문서.txt");
    std::fs::write(&file, "stuckkeyword").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let search = Search::new(index.clone(), vec![root.clone()], None, || {});
    assert!(eventually(
        || search.status().skipped == 1 && !search.status().indexing,
        "locked file attempt finishes"
    ));
    let log = std::fs::read_to_string(index.join("access-denied.jsonl")).unwrap();
    let entry: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!(entry["kind"], "file");
    assert_eq!(entry["path"], file.to_str().unwrap());
    assert_eq!(entry["reason"], "sharing_violation");

    let revision = search.revisions()[1];
    drop(lock);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(search.revisions()[1], revision);
    std::fs::write(root.join("other.txt"), "unrelatedkeyword").unwrap();
    assert!(eventually(
        || content(&search, "unrelatedkeyword").len() == 1,
        "new file is indexed after its own notification"
    ));
    assert!(content(&search, "stuckkeyword").is_empty());

    std::fs::write(&file, "updatedkeyword").unwrap();
    assert!(eventually(
        || content(&search, "updatedkeyword").len() == 1,
        "formerly locked file is indexed after it changes"
    ));
    assert_eq!(
        std::fs::read_to_string(index.join("access-denied.jsonl")).unwrap(),
        log
    );
}

#[test]
fn indexes_nested_pst_mail_and_attachment_and_reopens_by_node() {
    use pst_fixture::{
        UnicodePstAttachment, UnicodePstFile, UnicodePstMessage, UnicodePstRecipient,
        UnicodePstRecipientType,
    };
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("documents");
    let archives = root.join("mail").join("archive");
    std::fs::create_dir_all(&archives).unwrap();
    let archive = archives.join("inbox.pst");
    let document = work.path().join("fixture.docx");
    docx(&document, "Attachment benchmarkkeyword");
    let bytes = std::fs::read(&document).unwrap();
    let message = UnicodePstMessage {
        subject: "Archived meeting",
        sender_name: "Test Sender",
        sender_email: "sender@example.com",
        recipients: &[
            UnicodePstRecipient {
                name: "Actual Receiver",
                email: "receiver@example.net",
                recipient_type: UnicodePstRecipientType::To,
            },
            UnicodePstRecipient {
                name: "Carboncopy",
                email: "carbon@example.net",
                recipient_type: UnicodePstRecipientType::Cc,
            },
        ],
        body: "The workshop is near the copperfountain. hello    world. hello my name is world. HELLO_WORLD. 한글문서.",
        html_body: None,
        message_id: "<fixture@example.com>",
        delivery_time: 133_750_080_000_000_000,
    };
    let attachment = UnicodePstAttachment {
        filename: "fixture.docx",
        content_id: None,
        mime_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        data: &bytes,
    };
    drop(
        UnicodePstFile::create_in_folder_with_attachments(
            &archive,
            &["Projects", "2026"],
            &message,
            &[attachment],
        )
        .unwrap(),
    );
    let cache = work.path().join("index");
    let root = normalize_root(&root).unwrap();
    #[cfg(windows)]
    let lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(7)
            .open(&archive)
            .unwrap()
    };
    let search = Search::new(cache.clone(), vec![root.clone()], None, || {});
    #[cfg(windows)]
    {
        assert!(eventually(
            || search.mail_status().waiting == 1,
            "PST write-sharing lock"
        ));
        assert!(mail(&search, "copperfountain").is_empty());
        drop(lock);
    }
    assert!(eventually(
        || mail(&search, "copperfountain").len() == 1,
        "PST body at any depth"
    ));
    let hit = mail(&search, "copperfountain").pop().unwrap();
    assert_eq!(hit.subject, "Archived meeting");
    assert!(hit.from.contains("sender@example.com"));
    assert!(hit.to.contains("receiver@example.net"));
    assert!(!hit.to.contains("carbon@example.net"));
    assert_eq!(hit.received, Some(1_730_534_400));
    assert_eq!(hit.sent, hit.received);
    let location = hit.location;
    for text in [
        "benchmarkkeyword",
        "fixture.docx",
        "receiver",
        "hello world",
        "copperfountain OR benchmarkkeyword",
    ] {
        let hits = mail(&search, text);
        assert_eq!(hits.len(), 1, "{text}");
        assert_eq!(hits[0].location, location);
    }
    assert!(location.attachment.is_none());
    assert!(content(&search, "copperfountain").is_empty());
    let read = |search: &Search, query: &str| {
        let id = query_id();
        search.preview(id, location.clone(), query.to_owned());
        event(search, |event| match event {
            Event::Preview(_, current, preview) if current == id => Some(preview.unwrap()),
            _ => None,
        })
    };
    for (query, expected) in [
        ("copperfountain", &["copperfountain"][..]),
        ("hello world", &["hello    world", "HELLO_WORLD"]),
        ("subject:Archived", &["Archived"]),
        ("to:receiver", &["Receiver", "receiver"]),
        ("한글", &["한글"]),
    ] {
        let preview = read(&search, query);
        let matched: Vec<_> = preview
            .highlights
            .iter()
            .map(|range| &preview.text[range.clone()])
            .collect();
        assert_eq!(matched, expected, "{query}");
        let (snippet, ranges) = preview.snippet.unwrap();
        assert_eq!(
            ranges
                .iter()
                .map(|range| &snippet[range.clone()])
                .collect::<Vec<_>>(),
            expected
        );
    }
    let preview = read(&search, "attachment:fixture.docx");
    assert!(preview.highlights.is_empty());
    assert_eq!(preview.attachments.len(), 1);
    let (attachment_id, filename) = &preview.attachments[0];
    assert_eq!(filename, "fixture.docx");
    assert_eq!(
        preview.attachment_highlights[attachment_id],
        vec![0..filename.len()]
    );
    let saved = work.path().join("saved.docx");
    search.save_attachment(location.clone(), *attachment_id, saved.clone());
    event(&search, |event| match event {
        Event::Saved(result) => {
            result.unwrap();
            Some(())
        }
        _ => None,
    });
    assert_eq!(std::fs::read(saved).unwrap(), bytes);
    assert!(eventually(
        || search.mail_status().completed == 1,
        "archive checkpoint completed"
    ));
    assert!(cache.join("mail-v1.sqlite").is_file());
    drop(search);
    let reopened = Search::read_only(cache, vec![root], None, || {});
    assert_eq!(mail(&reopened, "benchmarkkeyword").len(), 1);
    assert!(!read(&reopened, "copperfountain").highlights.is_empty());
    reopened.set_roots(Vec::new());
    assert!(mail(&reopened, "benchmarkkeyword").is_empty());
}

#[test]
fn adjacent_search_matches_spacing_joined_and_underscore() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("files");
    std::fs::create_dir(&root).unwrap();
    for name in [
        "hello world",
        "hello    world",
        "helloworld",
        "hello_world",
        "hello my name is world",
        "world hello",
        "hello-world",
        "hello",
        "world",
    ] {
        std::fs::write(root.join(format!("{name}.txt")), name).unwrap();
    }
    let root = normalize_root(&root).unwrap();
    let search = Search::new(work.path().join("index"), vec![root], None, || {});
    assert!(eventually(
        || search.status().done == 9,
        "text fixtures indexed"
    ));
    let file_hits = files(&search, "hello world");
    assert_eq!(file_hits.len(), 4, "{file_hits:?}");
    let doc_hits = content(&search, "hello world");
    assert_eq!(doc_hits.len(), 4, "{doc_hits:?}");
}

#[test]
fn scans_and_watches_every_descendant_then_preserves_separately_registered_child() {
    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("search root");
    let child = root.join("subtree");
    let deep = child.join("level 2").join("level 3");
    std::fs::create_dir_all(&deep).unwrap();
    let document = deep.join("주간보고서_2026.docx");
    docx(&document, "냉각수 온도. The refrigerated fox.");
    std::fs::write(root.join("other.txt"), "unrelatedraven archive").unwrap();
    std::fs::write(work.path().join("outside.txt"), "outsidekeyword").unwrap();
    let long_dir = deep.join("a".repeat(110)).join("b".repeat(110));
    std::fs::create_dir_all(&long_dir).unwrap();
    std::fs::write(long_dir.join("extended-path.txt"), "extendedcormorant").unwrap();
    let root = normalize_root(&root).unwrap();
    let child = normalize_root(&child).unwrap();
    let document = deep
        .canonicalize()
        .unwrap()
        .join(document.file_name().unwrap());
    let cache = work.path().join("index");
    let search = Search::new(
        cache.clone(),
        vec![root.clone(), child.clone()],
        None,
        || {},
    );

    assert!(eventually(
        || files(&search, "ㅈㄱㅂㄱ ext:pdf;docx") == vec![document.clone()],
        "recursive initial-consonant file search"
    ));
    assert!(eventually(
        || files(&search, "folder: level 3")
            .iter()
            .any(|path| path.ends_with("level 3")),
        "complete path and folder filter"
    ));
    let id = query_id();
    search.query_names_ordered(
        id,
        "level 3".to_owned(),
        NameSearchMode::FolderName,
        0,
        None,
    );
    let matching_folders = event(&search, |event| match event {
        Event::Files(_, request, results) if request == id => Some(results),
        _ => None,
    });
    assert_eq!(matching_folders.total, 1);
    assert!(matching_folders.hits[0].is_dir);
    assert_eq!(
        matching_folders.hits[0].path.canonicalize().unwrap(),
        document.parent().unwrap()
    );
    assert!(eventually(
        || content(&search, "냉각수").len() == 1,
        "Korean DOCX content"
    ));
    assert_eq!(content(&search, "refrigerated").len(), 1);
    assert_eq!(content(&search, "unrelatedraven").len(), 1);
    assert_eq!(files(&search, "file: extended-path").len(), 1);
    assert_eq!(content(&search, "extendedcormorant").len(), 1);
    assert!(files(&search, "outside").is_empty());
    assert!(content(&search, "outsidekeyword").is_empty());

    let location = content(&search, "refrigerated").pop().unwrap();
    let id = query_id();
    search.preview(id, location, "refrigerated".to_owned());
    let hit = event(&search, |event| match event {
        Event::Preview(_, current, preview) if current == id => Some(preview.unwrap()),
        _ => None,
    });
    assert!(hit.text.contains("The refrigerated fox."));
    let (snippet, ranges) = hit.snippet.expect("query highlights the original text");
    assert!(
        ranges
            .iter()
            .any(|range| &snippet[range.clone()] == "refrigerated")
    );

    let incoming = work.path().join("incoming").join("inner");
    std::fs::create_dir_all(&incoming).unwrap();
    std::fs::write(incoming.join("fresh-note.txt"), "cobaltwalrus").unwrap();
    let added = child.join("moved-in");
    std::fs::rename(incoming.parent().unwrap(), &added).unwrap();
    assert!(eventually(
        || files(&search, "fresh-note").len() == 1,
        "populated directory moved in"
    ));
    assert!(eventually(
        || content(&search, "cobaltwalrus").len() == 1,
        "moved descendants indexed"
    ));
    let renamed = child.join("renamed");
    std::fs::rename(&added, &renamed).unwrap();
    assert!(eventually(
        || files(&search, "renamed/inner/fresh-note").len() == 1,
        "whole-tree rename"
    ));
    assert!(eventually(
        || content(&search, "cobaltwalrus")
            .first()
            .is_some_and(|result| result.path.starts_with(&renamed)),
        "content result follows rename"
    ));

    search.set_roots(vec![child]);
    assert!(files(&search, "other.txt").is_empty());
    assert!(content(&search, "unrelatedraven").is_empty());
    assert_eq!(files(&search, "ㅈㄱㅂㄱ").len(), 1);
    assert_eq!(content(&search, "refrigerated").len(), 1);
    std::fs::remove_dir_all(&renamed).unwrap();
    assert!(eventually(
        || files(&search, "fresh-note").is_empty(),
        "removed descendant path"
    ));
    assert!(eventually(
        || content(&search, "cobaltwalrus").is_empty(),
        "removed descendant body"
    ));
    search.set_roots(Vec::new());
    assert!(files(&search, "ㅈㄱㅂㄱ").is_empty());
    assert!(content(&search, "refrigerated").is_empty());
    assert!(eventually(
        || {
            let Ok(db) = rusqlite::Connection::open(cache.join("content-v1.sqlite")) else {
                return false;
            };
            db.query_row("SELECT COUNT(*) FROM source", [], |row| {
                row.get::<_, i64>(0)
            })
            .ok()
                == Some(0)
        },
        "removed roots purged from the persisted content inventory"
    ));
}

fn docx(path: &Path, text: &str) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    write!(zip, "<w:document xmlns:w=\"urn:test\"><w:body><w:tbl><w:tr><w:tc><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>").unwrap();
    zip.finish().unwrap();
}

fn query_id() -> u64 {
    NEXT_QUERY.fetch_add(1, Ordering::Relaxed)
}

fn files(search: &Search, query: &str) -> Vec<PathBuf> {
    let id = query_id();
    search.query_files(id, query.to_owned(), 0);
    event(search, |event| match event {
        Event::Files(_, current, results) if current == id => Some(
            results
                .hits
                .into_iter()
                .map(|hit| hit.path.canonicalize().unwrap_or(hit.path))
                .collect(),
        ),
        _ => None,
    })
}

fn mail(search: &Search, query: &str) -> Vec<winfinder_search::MailHit> {
    let id = query_id();
    search.query_mail(id, query.to_owned(), 0);
    event(search, |event| match event {
        Event::Mail(_, current, results) if current == id => Some(results.unwrap().hits),
        _ => None,
    })
}

fn content(search: &Search, query: &str) -> Vec<Location> {
    let id = query_id();
    search.query_content(id, query.to_owned(), 0);
    event(search, |event| match event {
        Event::Content(_, current, results) if current == id => Some(
            results
                .unwrap()
                .hits
                .into_iter()
                .map(|hit| hit.location)
                .collect(),
        ),
        _ => None,
    })
}

fn event<T>(search: &Search, mut filter: impl FnMut(Event) -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(result) = search.events().find_map(&mut filter) {
            return result;
        }
        assert!(Instant::now() < until, "search worker did not respond");
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn eventually(mut check: impl FnMut() -> bool, label: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(20);
    while Instant::now() < until {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    panic!("timed out: {label}");
}
