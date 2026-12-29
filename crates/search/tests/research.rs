use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, Instant},
};
use winfinder_search::{
    Event, Search,
    research::{RequestContext, Service},
};
fn context() -> RequestContext {
    RequestContext::new(Arc::new(AtomicBool::new(false)), Duration::from_secs(30))
}
fn policy(path: &Path, roots: &[PathBuf]) {
    let pending = path.with_extension("pending");
    std::fs::write(&pending, json!({"search_folders":roots}).to_string()).unwrap();
    std::fs::rename(pending, path).unwrap();
}
fn wait(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < until, "index fixture timed out");
        std::thread::sleep(Duration::from_millis(30));
    }
}
fn index(dir: &Path, root: &Path, query: &str) -> Search {
    let search = Search::new(
        dir.into(),
        vec![winfinder_search::normalize_root(root).unwrap()],
        None,
        || {},
    );
    wait(|| {
        search.query_content(7, query.into(), 0);
        search
            .events()
            .any(|e| matches!(e,Event::Content(_,7,Ok(ref r)) if !r.hits.is_empty()))
    });
    search
}
fn first(service: &Service, query: &str) -> String {
    service
        .search(&json!({"query":query,"kind":"documents"}), &context())
        .unwrap()["hits"][0]["source_id"]
        .as_str()
        .expect("fixture hit")
        .into()
}

#[test]
fn twenty_grounded_queries_work_with_writer_closed_and_citations_match() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    let cases = [
        ("무음", "RG3 무음의 확정 조치는?"),
        ("A2B", "A2B 연결 오류의 원인은?"),
        ("CARG3HEV686", "해당 이슈의 재현 조건은?"),
        ("timeoutfixture", "타임아웃 조건은?"),
        ("discoveryfixture", "discovery 완료 조건은?"),
        ("전원", "전원 복구 절차는?"),
        ("clockfixture", "클록 동기화 결과는?"),
        ("resetfixture", "리셋 시험 결과는?"),
        ("coldstartfixture", "콜드 스타트 시험은?"),
        ("softwarefixture", "적용 소프트웨어 버전은?"),
        ("hardwarefixture", "대상 하드웨어는?"),
        ("approvalfixture", "누가 변경을 승인했나?"),
        ("releasefixture", "배포 일정은?"),
        ("rollbackfixture", "복구 절차는?"),
        ("requirementfixture", "요구사항은 무엇인가?"),
        ("validationfixture", "검증 완료 조건은?"),
        ("proposalfixture", "제안 단계인 조치는?"),
        ("conflictfixture", "서로 다른 결론은?"),
        ("attachmentfixture", "첨부 문서의 결론은?"),
        ("limitationfixture", "남은 제약은?"),
    ];
    for (i, (term, question)) in cases.iter().enumerate() {
        std::fs::write(root.join(format!("case-{i:02}.txt")),format!("{term}\nQuestion: {question}\nEvidence {i}: verified fixture, not production facts.\n")).unwrap();
    }
    let dir = temp.path().join("index");
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let writer = index(&dir, &root, "limitationfixture");
    drop(writer);
    let service = Service::new(dir.clone(), state, None);
    for (i, (query, _)) in cases.iter().enumerate() {
        let id = first(&service, query);
        let read = service
            .read_source(&json!({"source_id":id}), &context())
            .unwrap();
        assert!(
            read["source"]["path"]
                .as_str()
                .unwrap()
                .ends_with(&format!("case-{i:02}.txt"))
        );
        assert!(
            read["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["text"].as_str().unwrap().contains(query))
        );
        for block in read["blocks"].as_array().unwrap() {
            assert!(block["locator"].as_str().unwrap().starts_with("line "));
            assert!(
                block["citation_id"]
                    .as_str()
                    .unwrap()
                    .starts_with("wf-cite-")
            );
        }
    }
    let status = service.get_status(&context()).unwrap();
    assert!(status["documents"]["updated_at"].is_string());
    assert_eq!(status["mode"], "read_only_last_index");
    assert!(
        service
            .search(&json!({"query":"absent_unique_keyword"}), &context())
            .unwrap()["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(std::fs::read_dir(&dir).unwrap().all(|p| {
        !p.unwrap()
            .file_name()
            .to_string_lossy()
            .contains("mcp.lock")
    }));
}

#[test]
fn changed_sources_pagination_scope_revocation_and_cancellation() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("long.txt");
    std::fs::write(&path, format!("queryfixture\n{}\n", "한글🙂".repeat(2000))).unwrap();
    let dir = temp.path().join("index");
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let writer = index(&dir, &root, "queryfixture");
    drop(writer);
    let service = Service::new(dir, state.clone(), None);
    let id = first(&service, "queryfixture");
    let read = service
        .read_source(&json!({"source_id":id,"max_chars":256}), &context())
        .unwrap();
    assert!(read["next_cursor"].is_string());
    assert!(
        read["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["text"].as_str().unwrap().chars().count())
            .sum::<usize>()
            <= 256
    );
    let cursor = read["next_cursor"].clone();
    let next = service
        .read_source(
            &json!({"source_id":id,"max_chars":256,"cursor":cursor}),
            &context(),
        )
        .unwrap();
    assert!(!next["blocks"].as_array().unwrap().is_empty());
    std::fs::write(&path, "queryfixture\nNew confirmed revision.").unwrap();
    let read = service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    assert_eq!(read["changed_since_index"], true);
    assert!(
        read["blocks"]
            .to_string()
            .contains("New confirmed revision")
    );
    assert!(
        service
            .read_source(&json!({"source_id":id,"cursor":cursor}), &context())
            .is_err()
    );
    policy(&state, &[]);
    assert_eq!(
        service
            .read_source(&json!({"source_id":id}), &context())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(
        service
            .search(&json!({"query":"queryfixture"}), &context())
            .unwrap()["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let cancelled = RequestContext::new(Arc::new(AtomicBool::new(true)), Duration::from_secs(1));
    assert!(service.get_status(&cancelled).is_err());
    std::fs::write(&state, "invalid JSON").unwrap();
    assert!(service.get_status(&context()).is_err());
}

#[test]
fn pst_mail_and_attachment_keep_separate_origins() {
    use pst_fixture::{UnicodePstAttachment, UnicodePstFile, UnicodePstMessage};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    let archive = root.join("mail.pst");
    let message = UnicodePstMessage {
        subject: "Research evidence",
        sender_name: "Tester",
        sender_email: "tester@example.com",
        recipients: &[],
        body: "mailbodyfixture: this is a proposal, not validated.",
        html_body: None,
        message_id: "<research@example.com>",
        delivery_time: 133750080000000000,
    };
    let attachment = UnicodePstAttachment {
        filename: "report.txt",
        content_id: None,
        mime_type: "text/plain",
        data: b"attachmentproof: validated on the bench.",
    };
    drop(
        UnicodePstFile::create_in_folder_with_attachments(
            &archive,
            &["Inbox"],
            &message,
            &[attachment],
        )
        .unwrap(),
    );
    let dir = temp.path().join("index");
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let writer = Search::new(dir.clone(), vec![root], None, || {});
    wait(|| writer.mail_status().completed == 1);
    drop(writer);
    let service = Service::new(dir, state, None);
    let result=service.search(&json!({"query":"attachmentproof","kind":"mail","filters":{"from":"tester@example.com"}}),&context()).unwrap();
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    let browse = service.search(&json!({"kind":"mail","filters":{"from":"tester@example.com", "after":"2000-01-01", "date_field":"received"},"sort":"date_desc"}), &context()).unwrap();
    assert_eq!(browse["candidate_count"], 1);
    let id = &result["hits"][0]["source_id"];
    let mail = service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    assert!(mail["blocks"].to_string().contains("proposal"));
    assert_eq!(
        mail["source"]["mail"]["from"],
        "Tester <tester@example.com>"
    );
    let attachment = &mail["attachments"][0];
    assert_eq!(attachment["name"], "report.txt");
    let read = service
        .read_source(&json!({"source_id":attachment["source_id"]}), &context())
        .unwrap();
    assert_eq!(read["source"]["kind"], "attachment");
    assert!(read["source"]["node"].is_number());
    assert!(
        read["blocks"]
            .to_string()
            .contains("validated on the bench")
    );
    assert!(
        read["blocks"][0]["locator"]
            .as_str()
            .unwrap()
            .starts_with("line ")
    );
}

#[test]
fn cached_sources_cannot_escape_through_replaced_directory_links() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("allowed");
    let nested = root.join("nested");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(
        nested.join("document.txt"),
        "publicfixture original document",
    )
    .unwrap();
    std::fs::write(outside.join("document.txt"), "PRIVATE outside scope").unwrap();
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let dir = temp.path().join("index");
    let writer = index(&dir, &root, "publicfixture");
    drop(writer);
    let service = Service::new(dir, state, None);
    let id = first(&service, "publicfixture");
    service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    std::fs::rename(&nested, temp.path().join("original")).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&nested)
            .arg(&outside)
            .output()
            .unwrap()
            .status
            .success()
    );
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &nested).unwrap();
    assert_eq!(
        service
            .read_source(&json!({"source_id":id}), &context())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(
        service
            .search(
                &json!({"query":"publicfixture","kind":"documents"}),
                &context()
            )
            .unwrap()["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    #[cfg(windows)]
    std::fs::remove_dir(&nested).unwrap();
}

fn zip_file(path: &Path, parts: &[(&str, &str)]) {
    use std::io::Write;
    let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in parts {
        archive
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(body.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
}

#[test]
fn office_locators_preserve_paragraph_and_presentation_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    zip_file(
        &root.join("note.docx"),
        &[(
            "word/document.xml",
            r#"<w:document xmlns:w="w"><w:p><w:r><w:t>paragraphfixture &amp; original evidence</w:t></w:r></w:p><w:p><w:r><w:t>second paragraph</w:t></w:r></w:p></w:document>"#,
        )],
    );
    zip_file(
        &root.join("slides.pptx"),
        &[
            (
                "ppt/slides/slide1.xml",
                r#"<a:p xmlns:a="a"><a:r><a:t>secondslidefixture</a:t></a:r></a:p>"#,
            ),
            (
                "ppt/slides/slide2.xml",
                r#"<a:p xmlns:a="a"><a:r><a:t>firstslidefixture</a:t></a:r></a:p>"#,
            ),
            (
                "ppt/presentation.xml",
                r#"<p:presentation xmlns:p="p" xmlns:r="r"><p:sldId r:id="secondPart"/><p:sldId r:id="firstPart"/></p:presentation>"#,
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                r#"<Relationships><Relationship Id="secondPart" Target="slides/slide2.xml"/><Relationship Id="firstPart" Target="slides/slide1.xml"/></Relationships>"#,
            ),
        ],
    );
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let dir = temp.path().join("index");
    let writer = index(&dir, &root, "firstslidefixture");
    drop(writer);
    let service = Service::new(dir, state, None);
    let id = first(&service, "paragraphfixture");
    let read = service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    assert_eq!(
        read["blocks"][0]["locator"],
        "word/document.xml, paragraph 1"
    );
    assert!(
        read["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("& original")
    );
    let id = first(&service, "firstslidefixture");
    let read = service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    assert_eq!(read["blocks"][0]["locator"], "slide 1");
    assert_eq!(
        read["blocks"][0]["text"].as_str().unwrap().trim(),
        "firstslidefixture"
    );
    assert_eq!(read["blocks"][1]["locator"], "slide 2");
}

#[test]
fn pdf_pages_and_spreadsheet_cells_keep_exact_locators() {
    use lopdf::{Document, Object, Stream, dictionary};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    zip_file(
        &root.join("cells.xlsx"),
        &[
            (
                "[Content_Types].xml",
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="회의" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="3"><c r="C3" t="inlineStr"><is><t>cellfixture approved requirement</t></is></c></row></sheetData></worksheet>"#,
            ),
        ],
    );
    let mut pdf = Document::with_version("1.7");
    let pages = pdf.new_object_id();
    let font =
        pdf.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let mut kids = Vec::new();
    for text in [
        "firstpagefixture confirmed original text",
        "secondpagefixture different verified text",
    ] {
        let stream = pdf.add_object(Stream::new(
            dictionary! {},
            format!("BT /F1 12 Tf 40 100 Td ({text}) Tj ET").into_bytes(),
        ));
        let page=pdf.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"Contents"=>stream,"Resources"=>dictionary!{"Font"=>dictionary!{"F1"=>font}},"MediaBox"=>vec![0.into(),0.into(),300.into(),200.into()]});
        kids.push(Object::Reference(page));
    }
    pdf.objects.insert(
        pages,
        dictionary! {"Type"=>"Pages","Kids"=>kids,"Count"=>2}.into(),
    );
    let catalog = pdf.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
    pdf.trailer.set("Root", catalog);
    pdf.save(root.join("pages.pdf")).unwrap();
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let dir = temp.path().join("index");
    let writer = index(&dir, &root, "firstpagefixture");
    drop(writer);
    let service = Service::new(dir, state, None);
    let id = first(&service, "cellfixture");
    let read = service
        .read_source(&json!({"source_id":id}), &context())
        .unwrap();
    assert_eq!(read["blocks"][0]["locator"], "sheet \"회의\"!C3");
    assert!(
        !service
            .search(&json!({"query":"회의","kind":"documents"}), &context())
            .unwrap()["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let id = first(&service, "secondpagefixture");
    let read = service
        .read_source(&json!({"source_id":id,"locator":"page 2"}), &context())
        .unwrap();
    assert_eq!(read["blocks"].as_array().unwrap().len(), 1);
    assert!(
        read["blocks"][0]["text"]
            .as_str()
            .unwrap()
            .contains("secondpagefixture")
    );
    assert_eq!(read["blocks"][0]["locator"], "page 2");
}

#[test]
fn search_paging_and_removed_original_do_not_reveal_cached_text() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    for i in 0..31 {
        std::fs::write(
            root.join(format!("page-{i:02}.txt")),
            "pagefixture stable indexed text",
        )
        .unwrap();
    }
    let state = temp.path().join("state.json");
    policy(&state, std::slice::from_ref(&root));
    let dir = temp.path().join("index");
    let writer = index(&dir, &root, "pagefixture");
    wait(|| writer.status().done == 31);
    drop(writer);
    let service = Service::new(dir, state.clone(), None);
    let page=service.search(&json!({"query":"pagefixture","kind":"documents","limit":20,"filters":{"extension":".txt"}}),&context()).unwrap();
    assert_eq!(page["hits"].as_array().unwrap().len(), 20);
    let second = service
        .search(&json!({"cursor":page["next_cursor"]}), &context())
        .unwrap();
    assert_eq!(second["hits"].as_array().unwrap().len(), 11);
    let ids: std::collections::HashSet<_> = page["hits"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["hits"].as_array().unwrap())
        .map(|hit| hit["source_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 31);
    let hit = &page["hits"][0];
    service
        .read_source(&json!({"source_id":hit["source_id"]}), &context())
        .unwrap();
    std::fs::remove_file(hit["path"].as_str().unwrap()).unwrap();
    assert_eq!(
        service
            .read_source(&json!({"source_id":hit["source_id"]}), &context())
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    policy(&state, &[]);
    assert!(
        service
            .search(&json!({"cursor":page["next_cursor"]}), &context())
            .is_err()
    );
}

#[test]
fn text_expansion_preserves_phrase_preference_and_filter_only_search() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("docs");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("gap.txt"),
        "RG3 vehicle recovery 노사운드 uniquegapfixture",
    )
    .unwrap();
    std::fs::write(root.join("report.txt"), "A3 report uniquegapfixture").unwrap();
    let dir = temp.path().join("index");
    let state = temp.path().join("state.json");
    policy(&state, &[root.clone()]);
    let writer = index(&dir, &root, "uniquegapfixture");
    wait(|| writer.status().done == 2);
    drop(writer);
    let service = Service::new(dir, state, None);
    let expanded = service
        .search(
            &json!({"query":"RG3 노사운드", "kind":"documents"}),
            &context(),
        )
        .unwrap();
    assert_eq!(expanded["expanded"], true);
    assert_eq!(expanded["candidate_count"], 1);
    let phrase = service
        .search(
            &json!({"query":"RG3 노사운드", "kind":"documents", "match_mode":"phrase"}),
            &context(),
        )
        .unwrap();
    assert_eq!(phrase["candidate_count"], 0);
    let alias = service
        .search(
            &json!({"query":"A3 reporter", "kind":"documents"}),
            &context(),
        )
        .unwrap();
    assert_eq!(alias["expanded"], true);
    assert_eq!(alias["candidate_count"], 1);
    let all = service
        .search(
            &json!({"kind":"documents", "filters":{"extension":"txt"}, "sort":"date_asc"}),
            &context(),
        )
        .unwrap();
    assert_eq!(all["candidate_count"], 2);
}
