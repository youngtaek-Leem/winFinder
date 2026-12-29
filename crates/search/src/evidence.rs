use crate::{Location, Ocr, extract};
use calamine::Reader as _;
use quick_xml::{Reader, events::Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufReader, Cursor, Read, Seek},
    path::Path,
    time::UNIX_EPOCH,
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    pub modified_ns: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Block {
    pub locator: String,
    pub text: String,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub warnings: Vec<String>,
    pub mail: Option<Value>,
    pub attachments: Vec<(u32, String)>,
}
#[derive(Serialize, Deserialize)]
struct Cached {
    schema: u32,
    version: Version,
    document: Document,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn key(location: &Location) -> String {
    digest(
        format!(
            "{}\0{:?}\0{:?}",
            crate::encode_path(&location.path),
            location.node,
            location.attachment
        )
        .as_bytes(),
    )
}
pub fn version(path: &Path) -> io::Result<Version> {
    let metadata = std::fs::metadata(crate::io_path(path))?;
    Ok(Version {
        size: metadata.len(),
        modified_ns: metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
            .to_string(),
    })
}
pub fn cache_read(dir: &Path, location: &Location, version: &Version) -> Option<Document> {
    cache_read_limit(dir, location, version, 96 * 1024 * 1024)
}
pub fn cache_read_small(dir: &Path, location: &Location, version: &Version) -> Option<Document> {
    cache_read_limit(dir, location, version, 2 * 1024 * 1024)
}
fn cache_read_limit(
    dir: &Path,
    location: &Location,
    version: &Version,
    max_bytes: u64,
) -> Option<Document> {
    let path = dir
        .join("evidence-v1")
        .join(format!("{}.json", key(location)));
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > max_bytes {
        return None;
    }
    let cached: Cached = serde_json::from_reader(BufReader::new(file)).ok()?;
    (cached.schema == 1 && &cached.version == version).then_some(cached.document)
}
pub fn cache_write(dir: &Path, location: &Location, version: Version, document: Document) {
    // Optional acceleration only; cache failure must never fail indexing.
    let dir = dir.join("evidence-v1");
    let _ = (|| -> io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", key(location)));
        let pending = path.with_extension("pending");
        std::fs::write(
            &pending,
            serde_json::to_vec(&Cached {
                schema: 1,
                version,
                document,
            })
            .map_err(io::Error::other)?,
        )?;
        std::fs::rename(pending, path)
    })();
}
pub fn joined(document: &Document) -> String {
    let mut text = String::new();
    for (index, block) in document.blocks.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        if block.locator.starts_with("sheet ") {
            text.push_str(&block.locator);
            text.push('\n');
        }
        text.push_str(&block.text);
    }
    text
}
pub fn file(path: &Path, ocr: &Ocr, running: &dyn Fn() -> bool) -> io::Result<Document> {
    let file = extract::open(path)?;
    if file.metadata()?.len() > 256 * 1024 * 1024 {
        return Err(io::Error::other("document exceeds 256 MiB"));
    }
    let kind = extract::extension(path);
    let cap = if ["pdf", "docx", "pptx", "xlsx"].contains(&kind.as_str()) {
        256 * 1024 * 1024
    } else {
        64 * 1024 * 1024
    };
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(io::Error::other("document exceeds extraction limit"));
    }
    attachment(&path.to_string_lossy(), &bytes, ocr, running)
}
pub fn attachment(
    name: &str,
    bytes: &[u8],
    ocr: &Ocr,
    running: &dyn Fn() -> bool,
) -> io::Result<Document> {
    if bytes.len() > 256 * 1024 * 1024 {
        return Err(io::Error::other("document exceeds 256 MiB"));
    }
    let kind = extract::extension(Path::new(name));
    if !["pdf", "docx", "pptx", "xlsx"].contains(&kind.as_str()) && bytes.len() > 64 * 1024 * 1024 {
        return Err(io::Error::other("text exceeds 64 MiB"));
    }
    let mut result = Document::default();
    let mut extracted_bytes = 0usize;
    match kind.as_str() {
        "pdf" => {
            let pdf = lopdf::Document::load_mem(bytes).map_err(io::Error::other)?;
            for (index, page) in pdf.get_pages().keys().copied().enumerate() {
                extract::check_running(running)?;
                let mut text = pdf.extract_text(&[page]).unwrap_or_default();
                if text
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .take(20)
                    .count()
                    < 20
                {
                    if let Some(ocr) = ocr {
                        text = ocr(bytes, &[index], running)?;
                    } else {
                        result.warnings.push(format!(
                            "page {}: OCR unavailable; text may be incomplete",
                            index + 1
                        ));
                    }
                }
                extracted_bytes += text.len();
                if extracted_bytes > 64 * 1024 * 1024 {
                    return Err(io::Error::other("PDF text too large"));
                }
                result.blocks.push(Block {
                    locator: format!("page {}", index + 1),
                    text,
                });
            }
        }
        "docx" | "pptx" => office(bytes, &mut result, running)?,
        "xlsx" => {
            let mut workbook: calamine::Xlsx<_> =
                calamine::Xlsx::new(Cursor::new(bytes)).map_err(io::Error::other)?;
            for sheet in workbook.sheet_names().to_vec() {
                let mut cells = workbook
                    .worksheet_cells_reader(&sheet)
                    .map_err(io::Error::other)?;
                while let Some(cell) = cells.next_cell().map_err(io::Error::other)? {
                    extract::check_running(running)?;
                    let (row, col) = cell.get_position();
                    let text = calamine::Data::from(cell.get_value().clone()).to_string();
                    if !text.is_empty() {
                        extracted_bytes += text.len();
                        if extracted_bytes > 64 * 1024 * 1024 || result.blocks.len() >= 500_000 {
                            return Err(io::Error::other("spreadsheet text too large"));
                        }
                        result.blocks.push(Block {
                            locator: format!("sheet {:?}!{}{}", sheet, column(col), row + 1),
                            text,
                        });
                    }
                }
            }
        }
        kind => {
            let text = if matches!(kind, "html" | "htm") {
                extract::html(&extract::decode(bytes))?
            } else {
                extract::decode(bytes)
            };
            if text.len() > 64 * 1024 * 1024 {
                return Err(io::Error::other("decoded text too large"));
            }
            for (index, line) in text.lines().enumerate() {
                if index >= 500_000 {
                    return Err(io::Error::other("too many text lines"));
                }
                extract::check_running(running)?;
                result.blocks.push(Block {
                    locator: format!("line {}", index + 1),
                    text: line.to_owned(),
                });
            }
        }
    }
    if result.blocks.iter().map(|b| b.text.len()).sum::<usize>() > 64 * 1024 * 1024 {
        return Err(io::Error::other("extracted text exceeds 64 MiB"));
    }
    Ok(result)
}
fn column(mut col: u32) -> String {
    let mut out = Vec::new();
    loop {
        out.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    out.iter().rev().collect()
}
fn member<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, name: &str) -> io::Result<Vec<u8>> {
    let mut file = archive.by_name(name).map_err(io::Error::other)?;
    if file.size() > 64 * 1024 * 1024 {
        return Err(io::Error::other("Office member too large"));
    }
    let mut out = Vec::new();
    file.read_to_end(&mut out)?;
    Ok(out)
}
fn office(bytes: &[u8], output: &mut Document, running: &dyn Fn() -> bool) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(io::Error::other)?;
    let mut names: Vec<_> = archive
        .file_names()
        .filter(|name| {
            ((name == &"word/document.xml"
                || [
                    "word/header",
                    "word/footer",
                    "word/footnotes",
                    "word/endnotes",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix)))
                && name.ends_with(".xml"))
                || ((name.starts_with("ppt/slides/slide")
                    || name.starts_with("ppt/notesSlides/notesSlide"))
                    && name.ends_with(".xml"))
        })
        .map(str::to_owned)
        .collect();
    names.sort();
    // Presentation order is in the relationship list, not in lexical slide filenames.
    let mut order = std::collections::HashMap::new();
    if let (Ok(presentation), Ok(relations)) = (
        member(&mut archive, "ppt/presentation.xml"),
        member(&mut archive, "ppt/_rels/presentation.xml.rels"),
    ) {
        let mut targets = std::collections::HashMap::new();
        let mut reader = Reader::from_reader(relations.as_slice());
        while let Ok(event) = reader.read_event() {
            match event {
                Event::Empty(tag) | Event::Start(tag)
                    if tag.local_name().as_ref() == b"Relationship" =>
                {
                    let attrs: std::collections::HashMap<_, _> = tag
                        .attributes()
                        .flatten()
                        .map(|a| {
                            (
                                a.key.as_ref().to_vec(),
                                String::from_utf8_lossy(&a.value).into_owned(),
                            )
                        })
                        .collect();
                    if let (Some(id), Some(target)) =
                        (attrs.get(b"Id".as_slice()), attrs.get(b"Target".as_slice()))
                    {
                        targets.insert(
                            id.clone(),
                            format!("ppt/{}", target.trim_start_matches("/ppt/")),
                        );
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        let mut reader = Reader::from_reader(presentation.as_slice());
        let mut index = 0;
        while let Ok(event) = reader.read_event() {
            match event {
                Event::Empty(tag) | Event::Start(tag) if tag.local_name().as_ref() == b"sldId" => {
                    index += 1;
                    for a in tag.attributes().flatten() {
                        if a.key.as_ref() == b"r:id" {
                            if let Some(path) =
                                targets.get(String::from_utf8_lossy(&a.value).as_ref())
                            {
                                order.insert(path.clone(), index);
                            }
                        }
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
    }
    names.sort_by_key(|name| (order.get(name).copied().unwrap_or(usize::MAX), name.clone()));
    let mut total_xml = 0usize;
    for name in names {
        extract::check_running(running)?;
        let xml = member(&mut archive, &name)?;
        total_xml += xml.len();
        if total_xml > 128 * 1024 * 1024 {
            return Err(io::Error::other("Office XML content too large"));
        }
        if name.starts_with("ppt/") {
            let mut text = String::new();
            extract::xml_text(Cursor::new(&xml), &mut text, running)?;
            let locator = order
                .get(&name)
                .map_or_else(|| format!("part {name}"), |index| format!("slide {index}"));
            if !text.is_empty() {
                output.blocks.push(Block { locator, text });
            }
        } else {
            let mut reader = Reader::from_reader(xml.as_slice());
            let mut text = String::new();
            let mut paragraph = 0;
            let mut in_text = false;
            loop {
                extract::check_running(running)?;
                match reader.read_event().map_err(io::Error::other)? {
                    Event::Start(tag) if tag.local_name().as_ref() == b"p" => {
                        paragraph += 1;
                        text.clear();
                    }
                    Event::Start(tag) if tag.local_name().as_ref() == b"t" => in_text = true,
                    Event::End(tag) if tag.local_name().as_ref() == b"t" => in_text = false,
                    Event::Text(value) if in_text => {
                        text.push_str(&value.xml_content().map_err(io::Error::other)?)
                    }
                    Event::CData(value) if in_text => {
                        text.push_str(&value.decode().map_err(io::Error::other)?)
                    }
                    Event::GeneralRef(value) if in_text => {
                        if let Some(c) = value.resolve_char_ref().map_err(io::Error::other)? {
                            text.push(c);
                        } else if let Some(c) = quick_xml::escape::resolve_predefined_entity(
                            &value.decode().map_err(io::Error::other)?,
                        ) {
                            text.push_str(c);
                        }
                    }
                    Event::Empty(tag) if matches!(tag.local_name().as_ref(), b"tab" | b"br") => {
                        text.push(' ')
                    }
                    Event::End(tag) if tag.local_name().as_ref() == b"p" => {
                        if !text.trim().is_empty() {
                            output.blocks.push(Block {
                                locator: format!("{name}, paragraph {paragraph}"),
                                text: std::mem::take(&mut text),
                            });
                        }
                    }
                    Event::Eof => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}
