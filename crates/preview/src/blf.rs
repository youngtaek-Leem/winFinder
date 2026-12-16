use std::fs::{File, Metadata};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use crate::filter::{Matcher, Scan};
use flate2::{Decompress, FlushDecompress, Status};

const LOG_CONTAINER: u32 = 10;
const MAX_OBJECT_BYTES: usize = 16 * 1024 * 1024;
const OBJECT_HEADER_BYTES: usize = 16;
const CHECKPOINT_INTERVAL: usize = 1_024;

pub const ROW_HEADER: &str = "        Time (s)    Ch  ID (hex)  Dir  Frame       DLC  Data";

#[derive(Clone, Copy, Default)]
pub struct Progress {
    pub frames: usize,
    pub scanned_bytes: u64,
    pub complete: bool,
    pub max_data_bytes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: Option<SystemTime>,
}

impl FileStamp {
    fn new(metadata: Metadata) -> Self {
        Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }

    fn verify(self, file: &File) -> io::Result<()> {
        if self != Self::new(file.metadata()?) {
            return Err(invalid(
                "미리보기 중 BLF 파일이 변경되었습니다. 다시 열어 주세요.",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Position {
    container_offset: u64,
    decoded_offset: usize,
}

#[derive(Default)]
pub struct Index {
    checkpoints: Vec<Position>,
    stamp: Option<FileStamp>,
    progress: Progress,
}

#[derive(Clone, Copy)]
pub struct Page {
    position: Position,
    stamp: FileStamp,
    checkpoint_row: usize,
    pub first: usize,
    count: usize,
}

impl Index {
    pub fn progress(&self) -> Progress {
        self.progress
    }

    pub fn page(&self, first: usize, count: usize) -> Option<Page> {
        let count = count.min(self.progress.frames.checked_sub(first)?);
        if count == 0 {
            return None;
        }
        let checkpoint = first / CHECKPOINT_INTERVAL;
        Some(Page {
            position: *self.checkpoints.get(checkpoint)?,
            stamp: self.stamp?,
            checkpoint_row: checkpoint * CHECKPOINT_INTERVAL,
            first,
            count,
        })
    }
}

pub fn build_index(
    path: &Path,
    index: &Mutex<Index>,
    cancelled: &AtomicBool,
    mut on_update: impl FnMut(),
) -> io::Result<()> {
    *index.lock().unwrap() = Index::default();
    if cancelled.load(Ordering::Relaxed) {
        return Ok(());
    }
    let file = File::open(path)?;
    let stamp = FileStamp::new(file.metadata()?);
    let mut input = BufReader::new(file);
    let start = read_file_header(&mut input)?;
    let mut stream = ContainerStream::new(input, start);
    let mut object = Vec::new();
    let mut pending = Vec::new();
    let mut progress = Progress::default();
    let mut objects = 0usize;
    let mut last_update = Instant::now();
    let mut publish = |progress, pending: &mut Vec<Position>| {
        let mut index = index.lock().unwrap();
        index.checkpoints.append(pending);
        index.progress = progress;
        index.stamp = Some(stamp);
        drop(index);
        on_update();
    };
    while !cancelled.load(Ordering::Relaxed) {
        let Some((position, bytes)) = stream.read_object(&mut object)? else {
            stamp.verify(stream.input.get_ref())?;
            progress.scanned_bytes = stamp.size;
            progress.complete = true;
            publish(progress, &mut pending);
            break;
        };
        let frame = Frame::parse(bytes)?;
        let has_frame = frame.is_some();
        if let Some(frame) = &frame {
            if progress.frames.is_multiple_of(CHECKPOINT_INTERVAL) {
                pending.push(position);
            }
            progress.frames += 1;
            progress.max_data_bytes = progress.max_data_bytes.max(frame.data.len());
        }
        objects += 1;
        if (has_frame && progress.frames == 1)
            || (objects.is_multiple_of(256) && last_update.elapsed() >= Duration::from_millis(60))
        {
            stamp.verify(stream.input.get_ref())?;
            progress.scanned_bytes = stream.next_offset;
            publish(progress, &mut pending);
            last_update = Instant::now();
        }
    }
    Ok(())
}

pub fn read_rows(path: &Path, page: Page, cancelled: &AtomicBool) -> io::Result<Vec<String>> {
    read_page(path, page, page.first..page.first + page.count, cancelled)
}

pub fn filter_rows(
    path: &Path,
    index: &Mutex<Index>,
    terms: &[String],
    case_sensitive: bool,
    scan: &mut Scan<'_>,
) -> io::Result<()> {
    let mut ids = Vec::new();
    let mut text_terms = Vec::new();
    for term in terms {
        if let Some(id) = filter_can_id(term) {
            ids.push(id);
        } else {
            text_terms.push(
                term.strip_prefix("text:")
                    .filter(|text| !text.is_empty())
                    .unwrap_or(term)
                    .to_owned(),
            );
        }
    }
    let text_matcher = if text_terms.is_empty() {
        None
    } else {
        let matcher = Matcher::new(&text_terms, case_sensitive)?;
        let kinds = FrameKind::LABELS.map(|label| matcher.matches_ascii(label));
        let directions = ["-", "Rx", "Tx"].map(|label| matcher.matches_ascii(label));
        Some((matcher, kinds, directions))
    };

    let stamp = index
        .lock()
        .unwrap()
        .stamp
        .ok_or_else(|| invalid("BLF 인덱스가 준비되지 않았습니다"))?;
    let file = File::open(path)?;
    stamp.verify(&file)?;
    let mut input = BufReader::new(file);
    let start = read_file_header(&mut input)?;
    let mut stream = ContainerStream::new(input, start);
    let mut object = Vec::new();
    let mut line = String::with_capacity(256);
    let mut row = 0;
    while !scan.cancelled.load(Ordering::Relaxed) {
        let Some((_, bytes)) = stream.read_object(&mut object)? else {
            break;
        };
        let found = if let Some(frame) = Frame::parse(bytes)? {
            let matches = frame.can_id().is_some_and(|id| ids.contains(&id))
                || text_matcher
                    .as_ref()
                    .is_some_and(|(matcher, kinds, directions)| {
                        kinds[frame.kind as usize] || directions[frame.direction()] || {
                            line.clear();
                            frame.write_line(&mut line);
                            matcher.matches_ascii(&line)
                        }
                    });
            let found = matches.then_some(row);
            row += 1;
            found
        } else {
            None
        };
        scan.record(stream.next_offset, found);
    }
    stamp.verify(stream.input.get_ref())?;
    scan.record(stamp.size, None);
    Ok(())
}

fn filter_can_id(term: &str) -> Option<u32> {
    let digits = term
        .strip_prefix("0x")
        .or_else(|| term.strip_prefix("0X"))
        .unwrap_or(term);
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let id = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        3 if id <= 0x7FF => Some(id),
        8 if id <= 0x1FFF_FFFF => Some(id | 0x8000_0000),
        _ => None,
    }
}

pub fn read_filtered_rows(
    path: &Path,
    index: &Mutex<Index>,
    rows: &[usize],
    cancelled: &AtomicBool,
) -> io::Result<Vec<String>> {
    let groups = {
        let index = index.lock().unwrap();
        rows.chunk_by(|a, b| a / CHECKPOINT_INTERVAL == b / CHECKPOINT_INTERVAL)
            .map(|group| {
                index
                    .page(group[0], 1)
                    .map(|page| (page, group))
                    .ok_or_else(|| invalid("BLF 프레임 인덱스를 찾을 수 없습니다"))
            })
            .collect::<io::Result<Vec<_>>>()?
    };
    let mut lines = Vec::with_capacity(rows.len());
    for (page, group) in groups {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        lines.extend(read_page(path, page, group.iter().copied(), cancelled)?);
    }
    Ok(lines)
}

fn read_page(
    path: &Path,
    page: Page,
    rows: impl ExactSizeIterator<Item = usize>,
    cancelled: &AtomicBool,
) -> io::Result<Vec<String>> {
    let mut lines = Vec::with_capacity(rows.len());
    let mut rows = rows.peekable();
    let mut file = File::open(path)?;
    page.stamp.verify(&file)?;
    file.seek(SeekFrom::Start(page.position.container_offset))?;
    let mut stream = ContainerStream::new(BufReader::new(file), page.position.container_offset);
    stream.seek_decoded(page.position.decoded_offset)?;
    let mut row = page.checkpoint_row;
    let mut object = Vec::new();
    while let Some(&wanted) = rows.peek() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let Some((_, bytes)) = stream.read_object(&mut object)? else {
            return Err(io::ErrorKind::UnexpectedEof.into());
        };
        if let Some(frame) = Frame::parse(bytes)? {
            if row == wanted {
                let mut line = String::new();
                frame.write_line(&mut line);
                lines.push(line);
                rows.next();
            }
            row += 1;
        }
    }
    page.stamp.verify(stream.input.get_ref())?;
    Ok(lines)
}

fn read_file_header(input: &mut impl Read) -> io::Result<u64> {
    let mut prefix = [0; 8];
    input.read_exact(&mut prefix)?;
    let file_header_size = u32_at(&prefix, 4) as usize;
    if &prefix[..4] != b"LOGG" || !(72..=64 * 1024).contains(&file_header_size) {
        return Err(invalid("BLF 파일 헤더가 올바르지 않습니다"));
    }
    skip_bytes(input, file_header_size - prefix.len())?;
    Ok(file_header_size as u64)
}

struct ContainerStream {
    input: BufReader<File>,
    container: Vec<u8>,
    compressed: Vec<u8>,
    container_offset: u64,
    next_offset: u64,
    cursor: usize,
}

impl ContainerStream {
    fn new(input: BufReader<File>, offset: u64) -> Self {
        Self {
            input,
            container: Vec::new(),
            compressed: Vec::new(),
            container_offset: offset,
            next_offset: offset,
            cursor: 0,
        }
    }

    fn fill(&mut self) -> io::Result<bool> {
        while self.cursor == self.container.len() {
            self.container.clear();
            self.cursor = 0;
            let Some(size) =
                read_container(&mut self.input, &mut self.container, &mut self.compressed)?
            else {
                return Ok(false);
            };
            self.container_offset = self.next_offset;
            self.next_offset += size as u64;
        }
        Ok(true)
    }

    fn seek_decoded(&mut self, offset: usize) -> io::Result<()> {
        if !self.fill()? || offset >= self.container.len() {
            return Err(invalid("BLF 인덱스 위치가 올바르지 않습니다"));
        }
        self.cursor = offset;
        Ok(())
    }

    fn read_object<'a>(
        &'a mut self,
        object: &'a mut Vec<u8>,
    ) -> io::Result<Option<(Position, &'a [u8])>> {
        let mut padding = 0;
        while self.fill()? {
            let first = self.container[self.cursor];
            if first == 0 && padding < 3 {
                self.cursor += 1;
                padding += 1;
                continue;
            }
            let position = Position {
                container_offset: self.container_offset,
                decoded_offset: self.cursor,
            };
            let available = self.container.len() - self.cursor;
            if available >= OBJECT_HEADER_BYTES {
                let (_, size) = object_sizes(&self.container[self.cursor..])?;
                if available >= size {
                    let start = self.cursor;
                    self.cursor += size;
                    return Ok(Some((position, &self.container[start..self.cursor])));
                }
            }
            // Only records crossing a container boundary need a scratch buffer.
            let mut base = [0; OBJECT_HEADER_BYTES];
            self.read_exact(&mut base)?;
            let (_, size) = object_sizes(&base)?;
            object.resize(size, 0);
            object[..base.len()].copy_from_slice(&base);
            self.read_exact(&mut object[base.len()..])?;
            return Ok(Some((position, object)));
        }
        Ok(None)
    }
}

impl Read for ContainerStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || !self.fill()? {
            return Ok(0);
        }
        let count = output.len().min(self.container.len() - self.cursor);
        output[..count].copy_from_slice(&self.container[self.cursor..self.cursor + count]);
        self.cursor += count;
        Ok(count)
    }
}

fn read_container(
    input: &mut impl BufRead,
    decoded: &mut Vec<u8>,
    compressed: &mut Vec<u8>,
) -> io::Result<Option<usize>> {
    if input.fill_buf()?.is_empty() {
        return Ok(None);
    }
    let mut base = [0; OBJECT_HEADER_BYTES];
    input.read_exact(&mut base)?;
    let (header_size, size) = object_sizes(&base)?;
    let object_type = u32_at(&base, 12);
    if object_type != LOG_CONTAINER {
        skip_bytes(input, size - base.len() + size % 4)?;
        return Ok(Some(size + size % 4));
    }
    if size - header_size < 16 {
        return Err(invalid("BLF 컨테이너 헤더가 잘렸습니다"));
    }
    skip_bytes(input, header_size - base.len())?;
    let mut container = [0; 16];
    input.read_exact(&mut container)?;
    let stored_size = size - header_size - container.len();
    let decoded_size = u32_at(&container, 8) as usize;
    if decoded_size > MAX_OBJECT_BYTES {
        return Err(invalid("BLF 컨테이너 크기가 미리보기 한도를 초과했습니다"));
    }
    match u16_at(&container, 0) {
        0 if decoded_size == stored_size => {
            decoded.resize(stored_size, 0);
            input.read_exact(decoded)?;
        }
        2 => {
            compressed.resize(stored_size, 0);
            input.read_exact(compressed)?;
            decoded.resize(decoded_size + 1, 0);
            let mut decoder = Decompress::new(true);
            let status = decoder
                .decompress(compressed, decoded, FlushDecompress::Finish)
                .map_err(|err| invalid(err.to_string()))?;
            if status != Status::StreamEnd || decoder.total_out() != decoded_size as u64 {
                return Err(invalid(
                    "BLF 컨테이너의 압축 데이터 크기가 올바르지 않습니다",
                ));
            }
            decoded.truncate(decoded_size);
        }
        0 => return Err(invalid("BLF 컨테이너의 데이터 크기가 올바르지 않습니다")),
        method => return Err(invalid(format!("지원하지 않는 BLF 압축 방식 {method}"))),
    }
    skip_bytes(input, size % 4)?;
    Ok(Some(size + size % 4))
}

fn skip_bytes(input: &mut impl Read, count: usize) -> io::Result<()> {
    if io::copy(&mut input.take(count as u64), &mut io::sink())? != count as u64 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn object_sizes(bytes: &[u8]) -> io::Result<(usize, usize)> {
    let header_size = u16_at(bytes, 4) as usize;
    let size = u32_at(bytes, 8) as usize;
    if &bytes[..4] != b"LOBJ"
        || !(OBJECT_HEADER_BYTES..=size).contains(&header_size)
        || size > MAX_OBJECT_BYTES
    {
        return Err(invalid("BLF 레코드 헤더 또는 크기가 올바르지 않습니다"));
    }
    Ok((header_size, size))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

struct Frame<'a> {
    ticks: u64,
    ten_micros: bool,
    channel: u16,
    id: Option<u32>,
    transmit: Option<bool>,
    kind: FrameKind,
    dlc: Option<u8>,
    data: &'a [u8],
}

impl<'a> Frame<'a> {
    fn can_id(&self) -> Option<u32> {
        self.id.map(|raw| {
            if raw & 0x8000_0000 == 0 {
                raw & 0x7FF
            } else {
                raw & 0x9FFF_FFFF
            }
        })
    }

    fn parse(object: &'a [u8]) -> io::Result<Option<Self>> {
        let object_type = u32_at(object, 12);
        let min_payload = match object_type {
            1 | 86 => 16, // CAN_MESSAGE, CAN_MESSAGE2
            2 => 4,       // CAN_ERROR
            73 => 24,     // CAN_ERROR_EXT
            100 => 84,    // CAN_FD_MESSAGE
            101 => 40,    // CAN_FD_MESSAGE_64
            _ => return Ok(None),
        };
        let min_header = match u16_at(object, 6) {
            1 => 32,
            2 => 40,
            _ => return Ok(None),
        };
        let header_size = u16_at(object, 4) as usize;
        let payload = &object[header_size..];
        if header_size < min_header || payload.len() < min_payload {
            return Err(invalid("CAN 프레임 레코드가 잘렸습니다"));
        }
        let ticks = u64::from_le_bytes(object[24..32].try_into().unwrap());
        let mut frame = Self {
            ticks,
            ten_micros: u32_at(object, 16) & 1 != 0,
            channel: u16_at(payload, 0),
            id: None,
            transmit: None,
            kind: FrameKind::Error,
            dlc: None,
            data: &[],
        };
        match object_type {
            2 => {}
            73 => {
                frame.id = Some(u32_at(payload, 16));
                frame.dlc = Some(payload[10]);
                frame.data =
                    &payload[24..][..(payload.len() - 24).min(usize::from(payload[10]).min(8))];
            }
            1 | 86 | 100 => {
                let flags = payload[2];
                let dlc = payload[3];
                let remote = flags & 0x80 != 0;
                frame.id = Some(u32_at(payload, 4));
                frame.transmit = Some(flags & 1 != 0);
                frame.dlc = Some(dlc);
                frame.kind = frame_kind(
                    remote,
                    object_type == 100 && payload[13] & 1 != 0,
                    object_type == 100 && payload[13] & 2 != 0,
                );
                if !remote {
                    frame.data = if object_type == 100 {
                        &payload[20..20 + usize::from(payload[14]).min(64)]
                    } else {
                        &payload[8..8 + usize::from(dlc).min(8)]
                    };
                }
            }
            101 => {
                let flags = u32_at(payload, 12);
                let remote = flags & 0x10 != 0;
                frame.channel = u16::from(payload[0]);
                frame.id = Some(u32_at(payload, 4));
                frame.transmit = Some(payload[34] != 0);
                frame.dlc = Some(payload[1]);
                frame.kind = frame_kind(remote, flags & 0x1000 != 0, flags & 0x2000 != 0);
                if !remote {
                    let extension_start = usize::from(payload[35]);
                    let payload_end = if extension_start == 0 {
                        payload.len()
                    } else {
                        extension_start
                            .saturating_sub(header_size)
                            .clamp(40, payload.len())
                    };
                    let data_end = (40 + usize::from(payload[2]).min(64)).min(payload_end);
                    frame.data = &payload[40..data_end];
                }
            }
            _ => unreachable!(),
        }
        Ok(Some(frame))
    }

    fn direction(&self) -> usize {
        match self.transmit {
            Some(true) => 2,
            Some(false) => 1,
            None => 0,
        }
    }

    fn write_line(&self, text: &mut String) {
        let (seconds, nanos) = if self.ten_micros {
            (self.ticks / 100_000, self.ticks % 100_000 * 10_000)
        } else {
            (self.ticks / 1_000_000_000, self.ticks % 1_000_000_000)
        };
        let mut decimal = itoa::Buffer::new();
        push_right(text, decimal.format(seconds), 6);
        text.push('.');
        let fraction = decimal.format(nanos);
        text.push_str(&"000000000"[fraction.len()..]);
        text.push_str(fraction);
        text.push_str("  ");
        push_right(text, decimal.format(self.channel), 4);
        text.push_str("  ");
        match self.can_id() {
            Some(raw) if raw & 0x8000_0000 != 0 => {
                push_hex(text, raw & 0x1FFF_FFFF, 8);
            }
            Some(raw) => {
                text.push_str("     ");
                push_hex(text, raw & 0x7FF, 3);
            }
            None => text.push_str("       -"),
        }
        text.push_str(["    -  ", "   Rx  ", "   Tx  "][self.direction()]);
        let kind = FrameKind::LABELS[self.kind as usize];
        text.push_str(kind);
        text.push_str(&SPACES[..12 - kind.len()]);
        if let Some(dlc) = self.dlc {
            push_right(text, decimal.format(dlc), 3);
        } else {
            text.push_str("  -");
        }
        if !self.data.is_empty() {
            text.push(' ');
            for &byte in self.data {
                text.push(' ');
                push_hex(text, u32::from(byte), 2);
            }
        }
    }
}

const SPACES: &str = "            ";
const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_right(text: &mut String, value: &str, width: usize) {
    text.push_str(&SPACES[..width.saturating_sub(value.len())]);
    text.push_str(value);
}

fn push_hex(text: &mut String, number: u32, digits: usize) {
    for digit in (0..digits).rev() {
        text.push(char::from(HEX[((number >> (digit * 4)) & 0xF) as usize]));
    }
}

#[derive(Clone, Copy)]
enum FrameKind {
    Error,
    Remote,
    FdBrs,
    Fd,
    Classic,
}

impl FrameKind {
    const LABELS: [&str; 5] = ["Error", "RTR", "CAN FD+BRS", "CAN FD", "CAN"];
}

fn frame_kind(remote: bool, fd: bool, brs: bool) -> FrameKind {
    match (remote, fd, brs) {
        (true, _, _) => FrameKind::Remote,
        (false, true, true) => FrameKind::FdBrs,
        (false, true, false) => FrameKind::Fd,
        _ => FrameKind::Classic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;
    use std::path::PathBuf;

    struct TempBlf(PathBuf);

    impl TempBlf {
        fn new(bytes: &[u8]) -> Self {
            let stamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("winfinder-blf-{stamp}.blf"));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }

    impl Drop for TempBlf {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn object(kind: u32, header_size: usize, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; header_size];
        bytes[..4].copy_from_slice(b"LOBJ");
        bytes[4..6].copy_from_slice(&(header_size as u16).to_le_bytes());
        let version = if header_size == 40 { 2u16 } else { 1 };
        bytes[6..8].copy_from_slice(&version.to_le_bytes());
        bytes[8..12].copy_from_slice(&((header_size + payload.len()) as u32).to_le_bytes());
        bytes[12..16].copy_from_slice(&kind.to_le_bytes());
        if header_size >= 32 {
            bytes[16] = 2;
            bytes[24..32].copy_from_slice(&125_000_000u64.to_le_bytes());
        }
        bytes.extend_from_slice(payload);
        bytes
    }

    fn file_header() -> Vec<u8> {
        let mut bytes = vec![0; 144];
        bytes[..4].copy_from_slice(b"LOGG");
        bytes[4..8].copy_from_slice(&144u32.to_le_bytes());
        bytes
    }

    fn append_container(file: &mut Vec<u8>, data: &[u8], compressed: bool) {
        let mut payload = vec![0; 16];
        payload[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        if compressed {
            payload[0] = 2;
            let mut encoder = ZlibEncoder::new(&mut payload, Compression::default());
            encoder.write_all(data).unwrap();
            encoder.finish().unwrap();
        } else {
            payload.extend_from_slice(data);
        }
        let object = object(LOG_CONTAINER, 16, &payload);
        file.extend_from_slice(&object);
        file.extend(std::iter::repeat_n(0, object.len() % 4));
    }

    #[test]
    fn reads_classic_and_fd_frames_across_containers() {
        let mut classic = [0; 16];
        classic[..10].copy_from_slice(&[1, 0, 1, 2, 0x23, 1, 0, 0, 0xAB, 0xCD]);
        let mut fd = [0; 84];
        fd[..8].copy_from_slice(&[2, 0, 0, 9, 0x67, 0x45, 0x23, 0x81]);
        fd[13] = 3;
        fd[14] = 12;
        fd[20..32].fill(0xEF);
        let mut fd64 = [0; 41];
        fd64[..8].copy_from_slice(&[3, 1, 1, 0, 0x56, 4, 0, 0]);
        fd64[13] = 0x10;
        fd64[34] = 1;
        fd64[40] = 0xAA;
        let mut data = object(101, 40, &fd64);
        data.push(0);
        data.extend(object(1, 32, &classic));
        data.extend(object(100, 32, &fd));
        let mut file = file_header();
        append_container(&mut file, &data[..20], true);
        append_container(&mut file, &data[20..], false);

        let file = TempBlf::new(&file);
        let index = Mutex::new(Index::default());
        let cancelled = AtomicBool::new(false);
        build_index(&file.0, &index, &cancelled, || {}).unwrap();
        let index = index.into_inner().unwrap();
        assert_eq!(index.progress().frames, 3);
        assert!(index.progress().complete);
        let lines = read_rows(&file.0, index.page(0, 3).unwrap(), &cancelled).unwrap();
        assert_eq!(
            lines[0].split_whitespace().collect::<Vec<_>>(),
            ["0.125000000", "3", "456", "Tx", "CAN", "FD", "1", "AA"]
        );
        assert_eq!(
            lines[1].split_whitespace().collect::<Vec<_>>(),
            ["0.125000000", "1", "123", "Tx", "CAN", "2", "AB", "CD"]
        );
        assert_eq!(
            lines[2].split_whitespace().take(7).collect::<Vec<_>>(),
            ["0.125000000", "2", "01234567", "Rx", "CAN", "FD+BRS", "9"]
        );
        assert_eq!(lines[2].matches("EF").count(), 12);

        let shared_index = Mutex::new(index);
        let results = Mutex::new(crate::filter::Results::default());
        let mut notify = || {};
        let mut scan = Scan::new(&results, &cancelled, &mut notify);
        let result = filter_rows(
            &file.0,
            &shared_index,
            &["tx".into(), "ab cd".into()],
            false,
            &mut scan,
        );
        scan.finish(result);
        let results = results.into_inner().unwrap();
        assert!(results.complete && results.error.is_none());
        assert_eq!(results.page(0, 3), [0, 1]);
        assert_eq!(
            read_filtered_rows(&file.0, &shared_index, &results.page(1, 2), &cancelled).unwrap(),
            lines[1..2]
        );

        for (query, expected) in [
            ("125", &[][..]),
            ("text:125", &[0, 1, 2][..]),
            ("123, 0x01234567", &[1, 2][..]),
            ("456, ab cd", &[0, 1][..]),
        ] {
            let results = Mutex::new(crate::filter::Results::default());
            let mut scan = Scan::new(&results, &cancelled, &mut notify);
            let result = filter_rows(
                &file.0,
                &shared_index,
                &crate::filter::terms(query).unwrap(),
                false,
                &mut scan,
            );
            scan.finish(result);
            let results = results.into_inner().unwrap();
            assert!(results.complete && results.error.is_none(), "{query}");
            assert_eq!(results.page(0, 3), expected, "{query}");
        }
    }

    #[test]
    fn reads_frames_after_the_old_limit_and_seeks_across_split_records() {
        let standard = object(1, 32, &[0; 16]);
        let mut last = [0; 16];
        last[..10].copy_from_slice(&[1, 0, 0, 2, 0x23, 1, 0, 0, 0xAB, 0xCD]);
        let last = object(1, 32, &last);
        let frames = CHECKPOINT_INTERVAL * 3 + 1;
        let mut decoded = standard.repeat(frames - 1);
        decoded.extend_from_slice(&last);
        let mut file = file_header();
        let split = decoded.len() - last.len() + 4;
        append_container(&mut file, &decoded[..split], true);
        append_container(&mut file, &decoded[split..], false);
        let file = TempBlf::new(&file);
        let index = Mutex::new(Index::default());
        let cancelled = AtomicBool::new(false);
        let mut samples = Vec::new();
        build_index(&file.0, &index, &cancelled, || {
            samples.push(index.lock().unwrap().progress().frames);
        })
        .unwrap();
        assert_eq!(samples.first(), Some(&1));
        let index = index.into_inner().unwrap();
        assert_eq!(index.progress().frames, frames);
        assert!(index.progress().complete);
        let lines = read_rows(&file.0, index.page(frames - 1, 32).unwrap(), &cancelled).unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("AB CD"));
    }

    #[test]
    fn rejects_an_incomplete_container_and_can_cancel_an_index() {
        let mut file = file_header();
        append_container(&mut file, &object(1, 32, &[0; 16]), true);
        file.truncate(file.len() - 5);
        let file = TempBlf::new(&file);
        let index = Mutex::new(Index::default());
        let cancelled = AtomicBool::new(false);
        assert!(build_index(&file.0, &index, &cancelled, || {}).is_err());
        cancelled.store(true, Ordering::Relaxed);
        build_index(&file.0, &index, &cancelled, || {}).unwrap();
        assert!(!index.lock().unwrap().progress().complete);
    }
}
