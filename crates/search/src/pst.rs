use crate::{Location, Ocr, Preview, extract, mail::PreviewField};
use outlook_pst::ltp::{
    prop_context::PropertyValue,
    table_context::{TableContext, TableRowData},
};
use outlook_pst::messaging::{
    attachment::{AnsiAttachment, Attachment, AttachmentData, UnicodeAttachment},
    message::{AnsiMessage, Message, UnicodeMessage},
    store::{AnsiStore, Store, UnicodeStore},
};
use outlook_pst::ndb::node_id::{NID_ROOT_FOLDER, NodeId, NodeIdType};
use outlook_pst::{AnsiPstFile, UnicodePstFile};
use std::fs::OpenOptions;
use std::io::{self, BufReader, Write};
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;

const MESSAGE_PROPERTIES: &[u16] = &[
    0x0037, 0x0c1a, 0x0c1f, 0x1000, 0x1009, 0x1013, 0x3fde, 0x3ffd, 0x0e04, 0x0e06, 0x0039, 0x5d01,
];
const ATTACHMENT_LIMIT: usize = 256 * 1024 * 1024;
const RTF_LIMIT: usize = 16 * 1024 * 1024;

pub(crate) enum Archive {
    Unicode(Rc<UnicodeStore>),
    Ansi(Rc<AnsiStore>),
}

impl Archive {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let input = extract::open_shared(path, false)?;
        match UnicodePstFile::read_from(Box::new(BufReader::new(input))) {
            Ok(pst) => Ok(Self::Unicode(UnicodeStore::read(Rc::new(pst))?)),
            Err(_) => {
                let input = extract::open_shared(path, false)?;
                let pst = AnsiPstFile::read_from(Box::new(BufReader::new(input)))?;
                Ok(Self::Ansi(AnsiStore::read(Rc::new(pst))?))
            }
        }
    }

    fn store(&self) -> &dyn Store {
        match self {
            Self::Unicode(store) => store.as_ref(),
            Self::Ansi(store) => store.as_ref(),
        }
    }

    pub(crate) fn message(&self, node: u32) -> io::Result<Mail> {
        let id = self
            .store()
            .properties()
            .make_entry_id(NodeId::from(node))?;
        match self {
            Self::Unicode(store) => Ok(Mail::Unicode(UnicodeMessage::read(
                store.clone(),
                &id,
                Some(MESSAGE_PROPERTIES),
            )?)),
            Self::Ansi(store) => Ok(Mail::Ansi(AnsiMessage::read(
                store.clone(),
                &id,
                Some(MESSAGE_PROPERTIES),
            )?)),
        }
    }

    pub(crate) fn root(&self) -> io::Result<u32> {
        let store = self.store();
        let root = store.properties().make_entry_id(NID_ROOT_FOLDER)?;
        if store.open_folder(&root).is_ok() {
            return Ok(u32::from(root.node_id()));
        }
        let fallback = store.properties().ipm_sub_tree_entry_id()?;
        store.open_folder(&fallback)?;
        Ok(u32::from(fallback.node_id()))
    }

    pub(crate) fn visit_folder(
        &self,
        node: u32,
        running: &dyn Fn() -> bool,
        mut visit: impl FnMut(bool, u32) -> io::Result<()>,
    ) -> io::Result<()> {
        let store = self.store();
        let id = store.properties().make_entry_id(NodeId::from(node))?;
        let folder = store.open_folder(&id)?;
        if let Some(tree) = folder.hierarchy_table() {
            for row in tree.rows_matrix() {
                extract::check_running(running)?;
                let id = NodeId::from(u32::from(row.id()));
                if matches!(id.id_type(), Ok(NodeIdType::NormalFolder)) {
                    visit(true, u32::from(id))?;
                }
            }
        }
        if let Some(table) = folder.contents_table() {
            for row in table.rows_matrix() {
                extract::check_running(running)?;
                visit(false, u32::from(row.id()))?;
            }
        }
        Ok(())
    }
}

pub(crate) enum Mail {
    Unicode(Rc<UnicodeMessage>),
    Ansi(Rc<AnsiMessage>),
}

impl Mail {
    fn message(&self) -> &dyn Message {
        match self {
            Self::Unicode(message) => message.as_ref(),
            Self::Ansi(message) => message.as_ref(),
        }
    }

    fn attachment(&self, id: u32) -> io::Result<Rc<dyn Attachment>> {
        Ok(match self {
            Self::Unicode(message) => {
                UnicodeAttachment::read(message.clone(), NodeId::from(id), None)?
            }
            Self::Ansi(message) => AnsiAttachment::read(message.clone(), NodeId::from(id), None)?,
        })
    }

    fn codepage(&self) -> Option<&'static encoding_rs::Encoding> {
        let properties = self.message().properties();
        [0x3fde, 0x3ffd].into_iter().find_map(|id| {
            let PropertyValue::Integer32(value) = properties.get(id)? else {
                return None;
            };
            match value {
                949 | 51949 => Some(encoding_rs::EUC_KR),
                65001 => Some(encoding_rs::UTF_8),
                1252 => Some(encoding_rs::WINDOWS_1252),
                _ => None,
            }
        })
    }

    fn header(&self, id: u16) -> String {
        self.message()
            .properties()
            .get(id)
            .map(|value| property_text(value, self.codepage()))
            .unwrap_or_default()
    }

    fn sender(&self) -> String {
        let name = self.header(0x0c1a);
        let mut address = self.header(0x5d01);
        if address.is_empty() {
            address = self.header(0x0c1f);
        }
        match (name.is_empty(), address.is_empty() || name == address) {
            (true, _) => address,
            (_, true) => name,
            _ => format!("{name} <{address}>"),
        }
    }

    pub(crate) fn body(&self) -> String {
        let plain = self.header(0x1000);
        if !plain.trim().is_empty() {
            return plain;
        }
        let html = self.header(0x1013);
        if !html.is_empty()
            && let Ok(text) = extract::html(&html)
            && !text.trim().is_empty()
        {
            return text;
        }
        let Some(PropertyValue::Binary(rtf)) = self.message().properties().get(0x1009) else {
            return String::new();
        };
        rtf_text(rtf.buffer()).unwrap_or_default()
    }

    pub(crate) fn headers(&self) -> Headers {
        Headers {
            subject: self.header(0x0037),
            from: self.sender(),
            to: self.recipients(),
            received: self.time(0x0e06),
            sent: self.time(0x0039),
        }
    }

    fn recipients(&self) -> String {
        let Some(table) = self.message().recipient_table() else {
            return self.header(0x0e04);
        };
        let codepage = self.codepage();
        let text = |row, id| {
            column(table.as_ref(), row, id)
                .map(|value| property_text(&value, codepage))
                .unwrap_or_default()
        };
        let recipients: Vec<_> = table
            .rows_matrix()
            .filter_map(|row| {
                if !matches!(
                    column(table.as_ref(), row, 0x0c15),
                    Some(PropertyValue::Integer32(1))
                ) {
                    return None;
                }
                let name = text(row, 0x3001);
                let mut address = text(row, 0x39fe);
                if address.is_empty() {
                    address = text(row, 0x3003);
                }
                let recipient = if name.is_empty() {
                    address
                } else if address.is_empty() || name == address {
                    name
                } else {
                    format!("{name} <{address}>")
                };
                (!recipient.is_empty()).then_some(recipient)
            })
            .collect();
        if recipients.is_empty() {
            self.header(0x0e04)
        } else {
            recipients.join("; ")
        }
    }

    fn time(&self, id: u16) -> Option<i64> {
        let PropertyValue::Time(filetime) = self.message().properties().get(id)? else {
            return None;
        };
        if *filetime <= 0 {
            return None;
        }
        let seconds = filetime
            .div_euclid(10_000_000)
            .checked_sub(11_644_473_600)?;
        chrono::DateTime::from_timestamp(seconds, 0).map(|date| date.timestamp())
    }

    pub(crate) fn evidence(
        &self,
        location: &Location,
        ocr: &Ocr,
        running: &dyn Fn() -> bool,
    ) -> io::Result<crate::evidence::Document> {
        let headers = self.headers();
        let rows = self.attachments();
        let mut document = if let Some(id) = location.attachment {
            let row = rows
                .iter()
                .find(|row| row.id == id)
                .ok_or_else(missing_node)?;
            if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT) {
                return Err(io::Error::other("attachment too large"));
            }
            let attachment = self.attachment(id)?;
            let name = attachment_name(self, row, attachment.as_ref());
            if !extract::supported(Path::new(&name))
                || extract::extension(Path::new(&name)) == "pst"
            {
                return Err(io::Error::other("unsupported attachment format"));
            }
            let Some(AttachmentData::Binary(bytes)) = attachment.data() else {
                return Err(missing_node());
            };
            crate::evidence::attachment(&name, bytes.buffer(), ocr, running)?
        } else {
            let body = self.body();
            crate::evidence::Document {
                blocks: vec![crate::evidence::Block {
                    locator: "mail body".into(),
                    text: body,
                }],
                ..Default::default()
            }
        };
        document.mail = Some(
            serde_json::json!({"subject":headers.subject,"from":headers.from,"to":headers.to,"received":headers.received,"sent":headers.sent,"node":location.node,"attachment":location.attachment}),
        );
        document.attachments = rows
            .into_iter()
            .map(|row| {
                let name = row
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("attachment-{}", row.id));
                (row.id, name)
            })
            .collect();
        Ok(document)
    }

    pub(crate) fn visit_attachments(
        &self,
        ocr: &Ocr,
        running: &dyn Fn() -> bool,
        mut visit: impl FnMut(u32, &str, &str, Option<&crate::evidence::Document>) -> io::Result<()>,
    ) -> io::Result<usize> {
        let mut skipped = 0;
        for row in self.attachments() {
            extract::check_running(running)?;
            if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT)
                || row.name.as_ref().is_some_and(|name| {
                    !extract::supported(Path::new(name))
                        || extract::extension(Path::new(name)) == "pst"
                })
            {
                if let Some(name) = &row.name {
                    visit(row.id, name, "", None)?;
                }
                if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT) {
                    skipped += 1;
                }
                continue;
            }
            let Ok(data) = self.attachment(row.id) else {
                if let Some(name) = &row.name {
                    visit(row.id, name, "", None)?;
                }
                skipped += 1;
                continue;
            };
            let name = attachment_name(self, &row, data.as_ref());
            let Some(AttachmentData::Binary(bytes)) = data.data() else {
                visit(row.id, &name, "", None)?;
                continue;
            };
            match crate::evidence::attachment(&name, bytes.buffer(), ocr, running) {
                Ok(document) => visit(
                    row.id,
                    &name,
                    &crate::evidence::joined(&document),
                    Some(&document),
                )?,
                Err(_) => {
                    extract::check_running(running)?;
                    visit(row.id, &name, "", None)?;
                    skipped += 1;
                }
            }
        }
        Ok(skipped)
    }

    fn attachments(&self) -> Vec<AttachmentRow> {
        let Some(table) = self.message().attachment_table() else {
            return Vec::new();
        };
        table
            .rows_matrix()
            .map(|row| {
                let id = u32::from(row.id());
                let name = [0x3707, 0x3704, 0x3001].into_iter().find_map(|property| {
                    let text =
                        property_text(&column(table.as_ref(), row, property)?, self.codepage());
                    (!text.is_empty()).then_some(text)
                });
                let size = column(table.as_ref(), row, 0x0e20).and_then(|value| match value {
                    PropertyValue::Integer32(size) if size >= 0 => Some(size as usize),
                    _ => None,
                });
                AttachmentRow { id, name, size }
            })
            .collect()
    }
}

struct AttachmentRow {
    id: u32,
    name: Option<String>,
    size: Option<usize>,
}

fn column(table: &dyn TableContext, row: &TableRowData, id: u16) -> Option<PropertyValue> {
    let context = table.context();
    let (column, value) = context
        .columns()
        .iter()
        .zip(row.columns(context).ok()?)
        .find(|(column, _)| column.prop_id() == id)?;
    table.read_column(value.as_ref()?, column.prop_type()).ok()
}

fn property_text(
    property: &PropertyValue,
    encoding: Option<&'static encoding_rs::Encoding>,
) -> String {
    let decode = |bytes: &[u8]| {
        let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        if encoding_rs::Encoding::for_bom(bytes).is_some() || std::str::from_utf8(bytes).is_ok() {
            extract::decode(bytes)
        } else if let Some(encoding) = encoding {
            encoding.decode(bytes).0.into_owned()
        } else {
            extract::decode(bytes)
        }
    };
    match property {
        PropertyValue::Unicode(value) => value.to_string(),
        PropertyValue::String8(value) => decode(value.buffer()),
        PropertyValue::Binary(value) => decode(value.buffer()),
        _ => String::new(),
    }
}

fn rtf_text(bytes: &[u8]) -> Option<String> {
    let raw_size = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
    let magic = bytes.get(8..12)?;
    if bytes.len() < 16 || bytes.len() > RTF_LIMIT || raw_size > RTF_LIMIT {
        return None;
    }
    if magic == b"MELA" && raw_size > bytes.len() - 16 {
        return None;
    }
    let text = compressed_rtf::decompress_rtf(bytes).ok()?;
    let original: Vec<_> = text.chars().map(|ch| ch as u8).collect();
    rtf_parser_tt::RtfDocument::from_bytes(&original)
        .ok()
        .map(|doc| doc.get_text())
}

pub(crate) struct Headers {
    pub subject: String,
    pub from: String,
    pub to: String,
    pub received: Option<i64>,
    pub sent: Option<i64>,
}

fn local_time(seconds: Option<i64>) -> String {
    seconds
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn attachment_name(mail: &Mail, row: &AttachmentRow, data: &dyn Attachment) -> String {
    if let Some(name) = &row.name {
        return name.clone();
    }
    [0x3707, 0x3704, 0x3001]
        .into_iter()
        .find_map(|id| {
            let text = property_text(data.properties().get(id)?, mail.codepage());
            (!text.is_empty()).then_some(text)
        })
        .unwrap_or_else(|| format!("attachment-{}", row.id))
}

pub(crate) fn preview(
    location: &Location,
    ocr: &Ocr,
    running: &dyn Fn() -> bool,
    mut highlight: impl FnMut(PreviewField, &str) -> Vec<Range<usize>>,
) -> io::Result<Preview> {
    let archive = Archive::open(&location.path)?;
    let mail = archive.message(location.node.ok_or_else(missing_node)?)?;
    let rows = mail.attachments();
    let mut preview = Preview::default();
    if let Some(id) = location.attachment {
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(missing_node)?;
        if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT) {
            return Err(io::Error::other("첨부파일이 256 MB를 초과합니다"));
        }
        let data = mail.attachment(id)?;
        let Some(AttachmentData::Binary(bytes)) = data.data() else {
            return Err(missing_node());
        };
        let name = attachment_name(&mail, row, data.as_ref());
        preview.text =
            extract::attachment(&name, bytes.buffer(), ocr, running)?.unwrap_or_default();
        preview.highlights = highlight(PreviewField::Attachment, &preview.text);
    } else {
        let headers = mail.headers();
        for (label, value, field) in [
            ("제목: ", headers.subject, PreviewField::Subject),
            ("보낸 사람: ", headers.from, PreviewField::Sender),
            ("받는 사람: ", headers.to, PreviewField::Recipient),
        ] {
            preview.text.push_str(label);
            let offset = preview.text.len();
            preview.highlights.extend(
                highlight(field, &value)
                    .into_iter()
                    .map(|range| offset + range.start..offset + range.end),
            );
            preview.text.push_str(&value);
            preview.text.push('\n');
        }
        preview.text.push_str(&format!(
            "받은 시각: {}\n보낸 시각: {}\n\n",
            local_time(headers.received),
            local_time(headers.sent),
        ));
        let body = mail.body();
        let offset = preview.text.len();
        preview.highlights.extend(
            highlight(PreviewField::Body, &body)
                .into_iter()
                .map(|range| offset + range.start..offset + range.end),
        );
        preview.text.push_str(&body);
    }
    if let Some(first) = preview.highlights.first() {
        let start = preview
            .text
            .floor_char_boundary(first.start.saturating_sub(240));
        let end = preview
            .text
            .ceil_char_boundary(first.end.saturating_add(560).min(preview.text.len()));
        let matches = preview
            .highlights
            .iter()
            .take_while(|range| range.end <= end)
            .map(|range| range.start - start..range.end - start)
            .collect();
        preview.snippet = Some((preview.text[start..end].to_owned(), matches));
    }
    preview.attachments = rows
        .into_iter()
        .map(|row| {
            let name = row
                .name
                .clone()
                .or_else(|| {
                    if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT) {
                        return None;
                    }
                    mail.attachment(row.id)
                        .ok()
                        .map(|data| attachment_name(&mail, &row, data.as_ref()))
                })
                .unwrap_or_else(|| format!("attachment-{}", row.id));
            let matches = highlight(PreviewField::Attachment, &name);
            if !matches.is_empty() {
                preview.attachment_highlights.insert(row.id, matches);
            }
            (row.id, name)
        })
        .collect();
    Ok(preview)
}

pub(crate) fn save(location: &Location, id: u32, destination: &Path) -> io::Result<()> {
    let archive = Archive::open(&location.path)?;
    let mail = archive.message(location.node.ok_or_else(missing_node)?)?;
    let row = mail
        .attachments()
        .into_iter()
        .find(|row| row.id == id)
        .ok_or_else(missing_node)?;
    if row.size.is_some_and(|size| size > ATTACHMENT_LIMIT) {
        return Err(io::Error::other("첨부파일이 256 MB를 초과합니다"));
    }
    let data = mail.attachment(id)?;
    let Some(AttachmentData::Binary(bytes)) = data.data() else {
        return Err(missing_node());
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(crate::io_path(destination))?;
    let result = file.write_all(bytes.buffer()).and_then(|_| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = std::fs::remove_file(crate::io_path(destination));
    }
    result
}

fn missing_node() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "원본 PST에서 해당 항목을 찾을 수 없습니다",
    )
}
