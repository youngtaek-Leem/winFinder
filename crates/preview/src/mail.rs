use crate::{MAX_TEXT_BYTES, Preview};
use mail_parser::{AddressList, MessageParser};
use std::fmt::Write;
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_MAIL_BYTES: u64 = 64 * 1024 * 1024;

pub fn load(path: &Path) -> Preview {
    match read_mail(path) {
        Ok((text, truncated)) => Preview::Text {
            text,
            truncated,
            encoding: "UTF-8".to_string(),
        },
        Err(error) => Preview::Error(format!("EML 파일을 미리 볼 수 없습니다: {error}")),
    }
}

fn read_mail(path: &Path) -> Result<(String, bool), String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_MAIL_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    let input_truncated = bytes.len() as u64 > MAX_MAIL_BYTES;
    bytes.truncate(MAX_MAIL_BYTES as usize);
    let message = MessageParser::new()
        .parse(&bytes)
        .ok_or_else(|| "메일 형식을 읽을 수 없습니다".to_string())?;

    let mut text = String::new();
    let _ = writeln!(text, "제목: {}", message.subject().unwrap_or("(제목 없음)"));
    append_addresses(&mut text, "보낸 사람", message.from());
    append_addresses(&mut text, "받는 사람", message.to());
    append_addresses(&mut text, "참조", message.cc());
    if let Some(date) = message.date() {
        let _ = writeln!(text, "보낸 날짜: {}", date.to_rfc822());
    }

    let mut attachments = message
        .attachments()
        .filter(|part| !part.is_inline())
        .peekable();
    if attachments.peek().is_some() {
        text.push_str("\n첨부 파일\n");
        for attachment in attachments {
            let _ = writeln!(
                text,
                "  • {}",
                attachment.attachment_name().unwrap_or("(이름 없음)")
            );
        }
    }

    text.push_str("\n");
    let mut has_body = false;
    let max_text = MAX_TEXT_BYTES as usize;
    for body in message.text_bodies().filter(|part| !part.trim().is_empty()) {
        if has_body {
            text.push_str("\n\n");
        }
        text.push_str(body.trim_end());
        has_body = true;
        if text.len() > max_text {
            break;
        }
    }
    if !has_body {
        text.push_str("(표시할 본문 없음)");
    }
    let text_truncated = text.len() > max_text;
    text.truncate(text.floor_char_boundary(max_text));
    Ok((text, input_truncated || text_truncated))
}

fn append_addresses(text: &mut String, label: &str, list: Option<AddressList<'_>>) {
    let Some(list) = list else { return };
    let mut addresses = list.mailboxes().peekable();
    if addresses.peek().is_none() {
        return;
    }
    let _ = write!(text, "{label}: ");
    for (index, mailbox) in addresses.enumerate() {
        if index != 0 {
            text.push_str(", ");
        }
        match (mailbox.name(), mailbox.address()) {
            (Some(name), Some(address)) if name != address => {
                let _ = write!(text, "{name} <{address}>");
            }
            (Some(value), _) | (_, Some(value)) => text.push_str(value),
            _ => {}
        }
    }
    text.push('\n');
}
