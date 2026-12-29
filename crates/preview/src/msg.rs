use crate::{MAX_TEXT_BYTES, Preview};
use cfb::CompoundFile;
use encoding_rs::Encoding;
use std::fmt::Write;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const PROPERTIES: &str = "__properties_version1.0";
const METADATA_LIMIT: u64 = 64 * 1024;
const BODY_LIMIT: u64 = MAX_TEXT_BYTES * 2;
const STORAGE_LIMIT: usize = 2_048;

struct Message {
    file: CompoundFile<File>,
    message_encoding: &'static Encoding,
    internet_encoding: Option<&'static Encoding>,
    truncated: bool,
}

pub fn load(path: &Path) -> Preview {
    match preview_text(path) {
        Ok((text, truncated)) => Preview::Text {
            text,
            truncated,
            encoding: "UTF-8".to_string(),
        },
        Err(error) => Preview::Error(format!("MSG 파일을 미리 볼 수 없습니다: {error}")),
    }
}

fn preview_text(path: &Path) -> io::Result<(String, bool)> {
    let root = Path::new("/");
    let mut message = Message {
        file: cfb::open(path)?,
        message_encoding: encoding_rs::WINDOWS_1252,
        internet_encoding: None,
        truncated: false,
    };
    let properties = message.read(&root.join(PROPERTIES), METADATA_LIMIT)?;
    let codepage = |tag| {
        let value = property_u32(property(&properties, 32, tag)?);
        codepage::to_encoding_no_replacement(u16::try_from(value).ok()?)
    };
    message.internet_encoding = codepage(0x3fde0003);
    message.message_encoding = codepage(0x3ffd0003)
        .or(message.internet_encoding)
        .unwrap_or(encoding_rs::WINDOWS_1252);

    let subject = message.first_string(root, &[0x0037, 0x0e1d]);
    let mut text = format!("제목: {}\n", subject.as_deref().unwrap_or("(제목 없음)"));
    let name = message.first_string(root, &[0x0c1a, 0x0042]);
    let address = message.first_string(root, &[0x5d01, 0x5d02, 0x0c1f, 0x0065]);
    append_field(&mut text, "보낸 사람", &mailbox(name, address));
    if let Some(date) = [0x00390040, 0x0e060040]
        .into_iter()
        .find_map(|tag| property(&properties, 32, tag))
        .filter(|value| *value != [0; 8])
        .and_then(|value| {
            let seconds = u64::from_le_bytes(value) / 10_000_000;
            chrono::DateTime::from_timestamp(seconds as i64 - 11_644_473_600, 0)
        })
    {
        append_field(&mut text, "날짜", &date.to_rfc3339());
    }

    let mut folders: Vec<PathBuf> = message
        .file
        .read_root_storage()
        .filter(|entry| {
            entry.is_storage()
                && (entry.name().starts_with("__recip_version1.0_")
                    || entry.name().starts_with("__attach_version1.0_"))
        })
        .take(STORAGE_LIMIT + 1)
        .map(|entry| entry.path().to_owned())
        .collect();
    message.truncated |= folders.len() > STORAGE_LIMIT;
    folders.truncate(STORAGE_LIMIT);
    folders.sort_unstable();

    let mut to = Vec::new();
    let mut cc = Vec::new();
    let mut attachments = String::new();
    let mut recipient_bytes = 0;
    for folder in folders {
        if folder
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("__recip_"))
        {
            let kind = message
                .read(&folder.join(PROPERTIES), METADATA_LIMIT)
                .ok()
                .and_then(|bytes| property(&bytes, 8, 0x0c150003))
                .map(property_u32);
            let name = message.first_string(&folder, &[0x3001]);
            let address = message.first_string(&folder, &[0x39fe, 0x3003]);
            let person = mailbox(name, address);
            recipient_bytes += person.len();
            match kind {
                Some(1) if !person.is_empty() => to.push(person),
                Some(2) if !person.is_empty() => cc.push(person),
                _ => {}
            }
        } else {
            let name = message.first_string(&folder, &[0x3707, 0x3704, 0x3001]);
            let _ = writeln!(
                attachments,
                "  • {}",
                name.as_deref().unwrap_or("(이름 없음)")
            );
        }
        if recipient_bytes + attachments.len() > MAX_TEXT_BYTES as usize {
            message.truncated = true;
            break;
        }
    }

    for (label, tag, recipients) in [("받는 사람", 0x0e04, to), ("참조", 0x0e03, cc)] {
        let value = if recipients.is_empty() {
            message.first_string(root, &[tag]).unwrap_or_default()
        } else {
            recipients.join(", ")
        };
        append_field(&mut text, label, &value);
    }
    if !attachments.is_empty() {
        text.push_str("\n첨부 파일\n");
        text.push_str(&attachments);
    }
    text.push('\n');
    let body = message.body(root);
    text.push_str(body.as_deref().unwrap_or("(표시할 본문 없음)"));
    let limit = MAX_TEXT_BYTES as usize;
    message.truncated |= text.len() > limit;
    text.truncate(text.floor_char_boundary(limit));
    Ok((text, message.truncated))
}

impl Message {
    fn read(&mut self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        let stream = self.file.open_stream(path)?;
        self.truncated |= stream.len() > limit;
        let mut bytes = Vec::new();
        stream.take(limit).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn first_string(&mut self, storage: &Path, tags: &[u16]) -> Option<String> {
        tags.iter()
            .find_map(|tag| self.string(storage, *tag, METADATA_LIMIT, self.message_encoding))
    }

    fn string(
        &mut self,
        storage: &Path,
        tag: u16,
        limit: u64,
        ansi_encoding: &'static Encoding,
    ) -> Option<String> {
        for (kind, encoding) in [(0x001f, encoding_rs::UTF_16LE), (0x001e, ansi_encoding)] {
            if let Ok(bytes) = self.read(
                &storage.join(format!("__substg1.0_{tag:04X}{kind:04X}")),
                limit,
            ) {
                let (decoded, _, _) = encoding.decode(&bytes);
                let value = decoded.trim_end_matches('\0').trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
        None
    }

    fn body(&mut self, root: &Path) -> Option<String> {
        // MSG stores a separate code page for the plain or HTML body.
        let body_encoding = self.internet_encoding.unwrap_or(self.message_encoding);
        if let Some(text) = self.string(root, 0x1000, BODY_LIMIT, body_encoding) {
            return Some(text);
        }
        let html = self
            .string(root, 0x1013, BODY_LIMIT, body_encoding)
            .or_else(|| {
                let bytes = self
                    .read(&root.join("__substg1.0_10130102"), BODY_LIMIT)
                    .ok()?;
                let encoding = match self.internet_encoding {
                    Some(encoding) => encoding,
                    None if std::str::from_utf8(&bytes).is_ok() => encoding_rs::UTF_8,
                    None => self.message_encoding,
                };
                Some(encoding.decode(&bytes).0.into_owned())
            });
        if let Some(html) = html {
            let text = mail_parser::decoders::html::html_to_text(&html);
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
        let bytes = self
            .read(&root.join("__substg1.0_10090102"), MAX_TEXT_BYTES)
            .ok()?;
        let raw_size = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?) as usize;
        if bytes.len() < 16
            || raw_size > BODY_LIMIT as usize
            || (&bytes[8..12] == b"MELA" && raw_size > bytes.len() - 16)
        {
            self.truncated |= raw_size > BODY_LIMIT as usize;
            return None;
        }
        let rtf = compressed_rtf::decompress_rtf(&bytes).ok()?;
        if rtf.len() as u64 > BODY_LIMIT {
            self.truncated = true;
            return None;
        }
        let rtf: Vec<_> = rtf.chars().map(|character| character as u8).collect();
        rtf_parser_tt::RtfDocument::from_bytes(&rtf)
            .ok()
            .map(|document| document.get_text())
    }
}

fn property(bytes: &[u8], header_size: usize, tag: u32) -> Option<[u8; 8]> {
    bytes
        .get(header_size..)?
        .chunks_exact(16)
        .find_map(|entry| {
            if entry[..4] == tag.to_le_bytes() {
                entry[8..].try_into().ok()
            } else {
                None
            }
        })
}

fn property_u32(value: [u8; 8]) -> u32 {
    u64::from_le_bytes(value) as u32
}

fn mailbox(name: Option<String>, address: Option<String>) -> String {
    match (name, address) {
        (Some(name), Some(address)) if name != address => format!("{name} <{address}>"),
        (Some(value), _) | (_, Some(value)) => value,
        _ => String::new(),
    }
}

fn append_field(text: &mut String, label: &str, value: &str) {
    if !value.is_empty() {
        let _ = writeln!(text, "{label}: {value}");
    }
}
