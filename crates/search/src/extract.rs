use crate::{RECALL_OR_OFFLINE, io_path};
use calamine::{Reader as _, Xlsx};
use quick_xml::{Reader, events::Event};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek};
use std::path::Path;
use zip::ZipArchive;

const MAX_INPUT: u64 = 256 * 1024 * 1024;
const MAX_TEXT: usize = 64 * 1024 * 1024;

pub(crate) fn supported(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "txt"
            | "md"
            | "log"
            | "csv"
            | "tsv"
            | "json"
            | "xml"
            | "ini"
            | "cfg"
            | "yaml"
            | "yml"
            | "toml"
            | "rst"
            | "html"
            | "htm"
            | "docx"
            | "xlsx"
            | "pptx"
            | "pdf"
            | "pst"
    )
}

pub(crate) fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(crate) fn open(path: &Path) -> io::Result<File> {
    open_shared(path, true)
}

pub(crate) fn open_shared(path: &Path, share_write: bool) -> io::Result<File> {
    let path = io_path(path);
    let metadata = std::fs::symlink_metadata(&path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "링크 대상입니다",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & RECALL_OR_OFFLINE != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "온라인 전용 파일입니다",
            ));
        }
    }
    #[cfg(not(windows))]
    let _ = RECALL_OR_OFFLINE;
    if !crate::same_path(&path, &std::fs::canonicalize(&path)?) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "링크 대상입니다",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(if share_write {
            0x1 | 0x2 | 0x4
        } else {
            0x1 | 0x4
        });
    }
    #[cfg(not(windows))]
    let _ = share_write;
    let file = options.open(&path)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW,
        };
        let mut buffer = vec![0u16; 32768];
        let count = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(file.as_raw_handle()),
                &mut buffer,
                FILE_NAME_NORMALIZED,
            )
        };
        if count == 0 || count as usize >= buffer.len() {
            return Err(io::Error::last_os_error());
        }
        let final_path = Path::new(&String::from_utf16_lossy(&buffer[..count as usize])).to_owned();
        if !crate::same_path(
            &crate::display_path(&path),
            &crate::display_path(&final_path),
        ) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "opened file target changed",
            ));
        }
    }
    Ok(file)
}

pub(crate) fn file(
    path: &Path,
    ocr: &crate::Ocr,
    running: &dyn Fn() -> bool,
) -> io::Result<String> {
    let file = open(path)?;
    if file.metadata()?.len() > MAX_INPUT {
        return Err(invalid("256 MB를 초과하는 문서입니다"));
    }
    parse(&extension(path), BufReader::new(file), ocr, running)
}

pub(crate) fn attachment(
    name: &str,
    bytes: &[u8],
    ocr: &crate::Ocr,
    running: &dyn Fn() -> bool,
) -> io::Result<Option<String>> {
    let kind = extension(Path::new(name));
    match kind.as_str() {
        "docx" | "xlsx" | "pptx" | "pdf" if bytes.len() as u64 <= MAX_INPUT => {
            parse(&kind, Cursor::new(bytes), ocr, running).map(Some)
        }
        _ => Ok(None),
    }
}

fn parse<R: BufRead + Seek>(
    kind: &str,
    input: R,
    ocr: &crate::Ocr,
    running: &dyn Fn() -> bool,
) -> io::Result<String> {
    match kind {
        "docx" | "pptx" => office_xml(input, kind == "docx", running),
        "xlsx" => xlsx(input, running),
        "pdf" => pdf(input, ocr, running),
        _ => {
            let mut bytes = Vec::new();
            input.take(MAX_TEXT as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > MAX_TEXT {
                return Err(invalid("텍스트가 64 MB를 초과합니다"));
            }
            let text = decode(&bytes);
            if matches!(kind, "html" | "htm") {
                html(&text)
            } else {
                Ok(text)
            }
        }
    }
}

pub(crate) fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding
            .decode_without_bom_handling(&bytes[bom..])
            .0
            .into_owned();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    detector
        .guess(None, chardetng::Utf8Detection::Allow)
        .decode(bytes)
        .0
        .into_owned()
}

pub(crate) fn html(text: &str) -> io::Result<String> {
    html2text::from_read(text.as_bytes(), 120).map_err(io::Error::other)
}

fn office_xml<R: Read + Seek>(
    input: R,
    word: bool,
    running: &dyn Fn() -> bool,
) -> io::Result<String> {
    let mut archive = ZipArchive::new(input).map_err(io::Error::other)?;
    let mut names: Vec<_> = archive
        .file_names()
        .filter(|name| {
            if word {
                *name == "word/document.xml"
                    || [
                        "word/header",
                        "word/footer",
                        "word/footnotes",
                        "word/endnotes",
                    ]
                    .iter()
                    .any(|prefix| name.starts_with(prefix) && name.ends_with(".xml"))
            } else {
                ["ppt/slides/slide", "ppt/notesSlides/notesSlide"]
                    .iter()
                    .any(|prefix| {
                        name.strip_prefix(prefix)
                            .and_then(|name| name.strip_suffix(".xml"))
                            .is_some_and(|number| number.bytes().all(|byte| byte.is_ascii_digit()))
                    })
            }
        })
        .map(str::to_owned)
        .collect();
    names.sort();
    let mut text = String::new();
    for name in names {
        check_running(running)?;
        let member = archive.by_name(&name).map_err(io::Error::other)?;
        if member.size() > MAX_INPUT {
            return Err(invalid("Office XML이 256 MB를 초과합니다"));
        }
        xml_text(BufReader::new(member), &mut text, running)?;
        push(&mut text, "\n")?;
    }
    Ok(text)
}

pub(crate) fn xml_text(
    input: impl BufRead,
    output: &mut String,
    running: &dyn Fn() -> bool,
) -> io::Result<()> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut in_text = false;
    loop {
        check_running(running)?;
        match reader
            .read_event_into(&mut buffer)
            .map_err(io::Error::other)?
        {
            Event::Start(tag) if tag.local_name().as_ref() == b"t" => in_text = true,
            Event::End(tag) if tag.local_name().as_ref() == b"t" => in_text = false,
            Event::End(tag) if matches!(tag.local_name().as_ref(), b"p" | b"tc" | b"tr") => {
                push(output, "\n")?;
            }
            Event::Empty(tag) if matches!(tag.local_name().as_ref(), b"br" | b"tab") => {
                push(output, " ")?;
            }
            Event::Text(text) if in_text => {
                push(output, &text.xml_content().map_err(io::Error::other)?)?
            }
            Event::CData(text) if in_text => {
                push(output, &text.decode().map_err(io::Error::other)?)?
            }
            Event::GeneralRef(reference) if in_text => {
                if let Some(ch) = reference.resolve_char_ref().map_err(io::Error::other)? {
                    push(output, ch.encode_utf8(&mut [0; 4]))?;
                } else {
                    let name = reference.decode().map_err(io::Error::other)?;
                    if let Some(value) = quick_xml::escape::resolve_predefined_entity(&name) {
                        push(output, value)?;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    Ok(())
}

fn xlsx<R: Read + Seek>(input: R, running: &dyn Fn() -> bool) -> io::Result<String> {
    let mut workbook = Xlsx::new(input).map_err(io::Error::other)?;
    let sheets = workbook.sheet_names().to_vec();
    let mut text = String::new();
    for sheet in sheets {
        check_running(running)?;
        push(&mut text, &sheet)?;
        push(&mut text, "\n")?;
        let mut cells = workbook
            .worksheet_cells_reader(&sheet)
            .map_err(io::Error::other)?;
        while let Some(cell) = cells.next_cell().map_err(io::Error::other)? {
            check_running(running)?;
            let value = calamine::Data::from(cell.get_value().clone());
            push(&mut text, &value.to_string())?;
            push(&mut text, "\n")?;
        }
    }
    Ok(text)
}

fn pdf<R: BufRead + Seek>(
    input: R,
    ocr: &crate::Ocr,
    running: &dyn Fn() -> bool,
) -> io::Result<String> {
    let mut bytes = Vec::new();
    input.take(MAX_INPUT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(invalid("PDF가 256 MB를 초과합니다"));
    }
    let document = lopdf::Document::load_mem(&bytes).map_err(io::Error::other)?;
    let mut text = String::new();
    let mut missing = Vec::new();
    let mut first_error = None;
    for (index, page) in document.get_pages().keys().copied().enumerate() {
        check_running(running)?;
        match document.extract_text(&[page]) {
            Ok(page_text) => {
                if page_text
                    .chars()
                    .filter(|ch| ch.is_alphanumeric())
                    .take(20)
                    .count()
                    < 20
                {
                    missing.push(index);
                }
                push(&mut text, &page_text)?;
                push(&mut text, "\n")?;
            }
            Err(err) => {
                first_error.get_or_insert(err);
                missing.push(index);
            }
        }
    }
    if !missing.is_empty() {
        if let Some(recognize) = ocr {
            push(&mut text, &recognize(&bytes, &missing, running)?)?;
        } else if text.trim().is_empty() {
            return Err(first_error
                .map_or_else(|| invalid("검색할 PDF 텍스트가 없습니다"), io::Error::other));
        }
    }
    Ok(text)
}

pub(crate) fn check_running(running: &dyn Fn() -> bool) -> io::Result<()> {
    if running() {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::Interrupted, "색인 취소"))
    }
}

fn push(output: &mut String, text: &str) -> io::Result<()> {
    if output.len() + text.len() > MAX_TEXT {
        return Err(invalid("추출 텍스트가 64 MB를 초과합니다"));
    }
    output.push_str(text);
    Ok(())
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{
        Document, Object, Stream,
        content::{Content, Operation},
        dictionary,
    };
    use std::io::Write;

    #[test]
    fn extracts_slides_spreadsheet_cells_and_pdf_text() {
        let work = tempfile::tempdir().unwrap();
        let word = work.path().join("word.docx");
        write_zip(
            &word,
            &[(
                "word/document.xml",
                r#"<w:document xmlns:w="urn:w"><w:body><w:p><w:r><w:t>Word 검색 문맥</w:t></w:r></w:p></w:body></w:document>"#,
            )],
        );
        assert!(
            crate::extract_office_preview(&word, &|| true)
                .unwrap()
                .contains("Word 검색 문맥")
        );
        assert_eq!(
            crate::extract_office_preview(&word, &|| false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        let slides = work.path().join("slides.pptx");
        write_zip(
            &slides,
            &[(
                "ppt/slides/slide1.xml",
                r#"<p:sld xmlns:p="urn:p" xmlns:a="urn:a"><a:p><a:r><a:t>발표 자료 &amp; review</a:t></a:r></a:p></p:sld>"#,
            )],
        );
        assert!(
            crate::extract_office_preview(&slides, &|| true)
                .unwrap()
                .contains("발표 자료 & review")
        );

        let table = work.path().join("table.xlsx");
        write_zip(
            &table,
            &[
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
                    r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>앰프 요구사항</t></is></c></row></sheetData></worksheet>"#,
                ),
            ],
        );
        assert!(
            crate::extract_office_preview(&table, &|| true)
                .unwrap()
                .contains("앰프 요구사항")
        );

        let pdf = work.path().join("text.pdf");
        write_pdf(&pdf);
        assert!(
            file(&pdf, &None, &|| true)
                .unwrap()
                .contains("Document text on the second line")
        );
    }

    fn write_zip(path: &Path, members: &[(&str, &str)]) {
        let mut archive = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, text) in members {
            archive
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            archive.write_all(text.as_bytes()).unwrap();
        }
        archive.finish().unwrap();
    }

    fn write_pdf(path: &Path) {
        let mut pdf = Document::with_version("1.7");
        let pages = pdf.new_object_id();
        let font = pdf.add_object(
            dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
        );
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 18.into()]),
                Operation::new("Td", vec![36.into(), 50.into()]),
                Operation::new(
                    "Tj",
                    vec![Object::string_literal("Document text on the second line")],
                ),
                Operation::new("ET", vec![]),
            ],
        };
        let contents = pdf.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = pdf.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => contents,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        });
        pdf.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(page)], "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 700.into(), 240.into()],
            }),
        );
        let root = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        pdf.trailer.set("Root", root);
        pdf.save(path).unwrap();
    }
}
