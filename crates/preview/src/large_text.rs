use encoding_rs::Encoding;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const CHECKPOINT_LINES: u64 = 256;
const SCAN_BYTES: usize = 1024 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;
const MAX_SEARCH_RESULTS: usize = 100_000;

#[derive(Clone, Debug)]
pub struct LineIndex {
    pub checkpoints: Vec<(u64, u64)>,
    pub line_count: u64,
    pub scanned_bytes: u64,
    pub file_size: u64,
    pub complete: bool,
}

impl LineIndex {
    pub fn new(file_size: u64) -> Self {
        Self {
            checkpoints: vec![(0, 0)],
            line_count: 1,
            scanned_bytes: 0,
            file_size,
            complete: false,
        }
    }
}

fn line_code_unit(data: &[u8], at: usize, utf16le: bool, utf16be: bool) -> Option<u16> {
    if utf16le {
        Some(u16::from_le_bytes(*data.get(at..at + 2)?.first_chunk()?))
    } else if utf16be {
        Some(u16::from_be_bytes(*data.get(at..at + 2)?.first_chunk()?))
    } else {
        data.get(at).map(|byte| u16::from(*byte))
    }
}

fn line_break_len(
    data: &[u8],
    at: usize,
    utf16le: bool,
    utf16be: bool,
    final_chunk: bool,
) -> Option<usize> {
    let unit = if utf16le || utf16be { 2 } else { 1 };
    let value = line_code_unit(data, at, utf16le, utf16be)?;
    match value {
        0x0a => Some(unit),
        0x0d => match line_code_unit(data, at + unit, utf16le, utf16be) {
            Some(0x0a) => Some(unit * 2),
            Some(_) => Some(unit),
            None if final_chunk => Some(unit),
            None => None,
        },
        _ => None,
    }
}

fn count_text_line_breaks(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut count = 0;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\r' => {
                count += 1;
                at += if bytes.get(at + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
            }
            b'\n' => {
                count += 1;
                at += 1;
            }
            _ => at += 1,
        }
    }
    count
}

pub fn detect_encoding(path: &Path) -> io::Result<&'static Encoding> {
    let mut sample = vec![0; 256 * 1024];
    let length = File::open(path)?.read(&mut sample)?;
    sample.truncate(length);
    if sample.starts_with(&[0xff, 0xfe]) {
        return Ok(encoding_rs::UTF_16LE);
    }
    if sample.starts_with(&[0xfe, 0xff]) {
        return Ok(encoding_rs::UTF_16BE);
    }
    if std::str::from_utf8(&sample).is_ok() {
        return Ok(encoding_rs::UTF_8);
    }
    let mut detector = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    detector.feed(&sample, true);
    Ok(detector.guess(None, chardetng::Utf8Detection::Allow))
}

pub fn build_index(
    path: &Path,
    index: &mut LineIndex,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(&LineIndex),
) -> io::Result<()> {
    let metadata = std::fs::metadata(path)?;
    index.file_size = metadata.len();
    let mut file = File::open(path)?;
    let mut buf = vec![0; SCAN_BYTES];
    let mut offset = 0u64;
    let mut line = 0u64;
    let mut overlap = Vec::new();
    let mut utf16le = false;
    let mut utf16be = false;
    let mut bom_checked = false;
    loop {
        if cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let count = file.read(&mut buf)?;
        if count == 0 {
            break;
        }
        let mut data = Vec::with_capacity(overlap.len() + count);
        data.extend_from_slice(&overlap);
        data.extend_from_slice(&buf[..count]);
        let base = offset.saturating_sub(overlap.len() as u64);
        if !bom_checked {
            utf16le = data.starts_with(&[0xff, 0xfe]);
            utf16be = data.starts_with(&[0xfe, 0xff]);
            bom_checked = true;
        }
        let unit = if utf16le || utf16be { 2 } else { 1 };
        let is_final_chunk = offset + count as u64 == metadata.len();
        let mut at = 0;
        while at + unit <= data.len() {
            if let Some(break_len) = line_break_len(&data, at, utf16le, utf16be, is_final_chunk) {
                let absolute = base + at as u64 + break_len as u64;
                // A delimiter fully contained in the overlap was already indexed.
                if at + break_len as usize > overlap.len() {
                    line += 1;
                    if line.is_multiple_of(CHECKPOINT_LINES) {
                        index.checkpoints.push((line, absolute));
                    }
                }
                at += break_len as usize;
            } else {
                if at + unit == data.len()
                    && line_code_unit(&data, at, utf16le, utf16be) == Some(0x0d)
                    && !is_final_chunk
                {
                    break;
                }
                at += unit;
            }
        }
        overlap.clear();
        let keep = if utf16le || utf16be { 4 } else { 2 };
        if keep > 0 {
            overlap.extend_from_slice(&data[data.len().saturating_sub(keep)..]);
        }
        offset += count as u64;
        index.line_count = line + 1;
        index.scanned_bytes = offset;
        if offset.is_multiple_of((SCAN_BYTES * 8) as u64) || offset == metadata.len() {
            progress(index);
        }
    }
    index.complete = true;
    index.scanned_bytes = metadata.len();
    progress(index);
    Ok(())
}

struct TextLines {
    file: File,
    buffer: Vec<u8>,
    cursor: usize,
    end: usize,
    offset: u64,
    eof: bool,
    done: bool,
    utf16le: bool,
    utf16be: bool,
}

impl TextLines {
    fn new(file: File, encoding: &'static Encoding) -> Self {
        Self {
            file,
            buffer: vec![0; 64 * 1024],
            cursor: 0,
            end: 0,
            offset: 0,
            eof: false,
            done: false,
            utf16le: encoding == encoding_rs::UTF_16LE,
            utf16be: encoding == encoding_rs::UTF_16BE,
        }
    }

    fn seek(&mut self, offset: u64) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(offset))?;
        self.offset = offset;
        self.cursor = 0;
        self.end = 0;
        self.eof = false;
        self.done = false;
        Ok(())
    }

    // A line can span any number of buffers. The visitor never needs the whole line in memory.
    fn next(&mut self, mut visit: impl FnMut(&[u8], bool) -> io::Result<()>) -> io::Result<bool> {
        if self.done {
            return Ok(false);
        }
        let unit = if self.utf16le || self.utf16be { 2 } else { 1 };
        loop {
            while !self.eof && self.end - self.cursor < 2 * unit {
                let remaining = self.end - self.cursor;
                self.buffer.copy_within(self.cursor..self.end, 0);
                let read = self.file.read(&mut self.buffer[remaining..])?;
                self.cursor = 0;
                self.end = remaining + read;
                self.eof = read == 0;
            }

            let bytes = &self.buffer[self.cursor..self.end];
            let safe_end = if self.eof {
                bytes.len()
            } else {
                (bytes.len() / unit - 1) * unit
            };
            let newline = if unit == 1 {
                memchr::memchr2(b'\r', b'\n', &bytes[..safe_end])
            } else {
                (0..safe_end).step_by(unit).find(|&at| {
                    matches!(
                        line_code_unit(bytes, at, self.utf16le, self.utf16be),
                        Some(0x0a | 0x0d)
                    )
                })
            };
            if let Some(at) = newline {
                let delimiter =
                    line_break_len(bytes, at, self.utf16le, self.utf16be, self.eof).unwrap();
                visit(&bytes[..at], true)?;
                self.cursor += at + delimiter;
                self.offset += (at + delimiter) as u64;
                return Ok(true);
            }
            visit(&bytes[..safe_end], self.eof)?;
            self.cursor += safe_end;
            self.offset += safe_end as u64;
            if self.eof {
                self.done = true;
                return Ok(true);
            }
        }
    }
}

pub fn read_lines(
    path: &Path,
    encoding: &'static Encoding,
    index: &LineIndex,
    first_line: u64,
    count: usize,
) -> io::Result<Vec<(u64, String)>> {
    let rows: Vec<_> = (first_line..index.line_count)
        .take(count)
        .map(|row| row as usize)
        .collect();
    read_groups(
        path,
        encoding,
        &checkpoints(index, &rows),
        &rows,
        &AtomicBool::new(false),
    )
}

fn checkpoints(index: &LineIndex, rows: &[usize]) -> Vec<(u64, u64)> {
    rows.iter()
        .map(|&row| {
            let at = index
                .checkpoints
                .partition_point(|(line, _)| *line <= row as u64);
            index
                .checkpoints
                .get(at.saturating_sub(1))
                .copied()
                .unwrap_or((0, 0))
        })
        .collect()
}

pub fn read_filtered_lines(
    path: &Path,
    encoding: &'static Encoding,
    index: &std::sync::Mutex<LineIndex>,
    rows: &[usize],
    cancelled: &AtomicBool,
) -> io::Result<Vec<(u64, String)>> {
    let checkpoints = checkpoints(&index.lock().unwrap(), rows);
    read_groups(path, encoding, &checkpoints, rows, cancelled)
}

fn read_groups(
    path: &Path,
    encoding: &'static Encoding,
    checkpoints: &[(u64, u64)],
    rows: &[usize],
    cancelled: &AtomicBool,
) -> io::Result<Vec<(u64, String)>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = TextLines::new(File::open(path)?, encoding);
    let mut active = None;
    let mut row = 0;
    let mut raw = Vec::new();
    let mut output = Vec::with_capacity(rows.len());
    for (&wanted, &checkpoint) in rows.iter().zip(checkpoints) {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        if active != Some(checkpoint) && row != wanted {
            input.seek(checkpoint.1)?;
            row = checkpoint.0 as usize;
        }
        active = Some(checkpoint);
        while row <= wanted {
            let keep = row == wanted;
            let mut truncated = false;
            if !input.next(|bytes, _| {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if keep {
                    let count = bytes.len().min(MAX_LINE_BYTES - raw.len());
                    raw.extend_from_slice(&bytes[..count]);
                    truncated |= count < bytes.len();
                }
                Ok(())
            })? {
                return Ok(output);
            }
            if keep {
                let (text, _) = encoding.decode_without_bom_handling(&raw);
                let mut text = if row == 0 {
                    text.trim_start_matches('\u{feff}').to_string()
                } else {
                    text.into_owned()
                };
                if truncated {
                    text.push_str(" … [줄 표시 제한]");
                }
                output.push((row as u64, text));
                raw.clear();
            }
            row += 1;
        }
    }
    Ok(output)
}

pub fn filter_lines(
    path: &Path,
    encoding: &'static Encoding,
    matcher: &crate::filter::Matcher,
    scan: &mut crate::filter::Scan<'_>,
) -> io::Result<()> {
    let mut input = TextLines::new(File::open(path)?, encoding);
    let metadata = input.file.metadata()?;
    let mut row = 0;
    let mut scratch = String::new();
    let mut decoded = String::new();
    let mut overlap = Vec::new();
    while !scan.cancelled.load(Ordering::Relaxed) {
        let mut fragment_offset = input.offset;
        let mut decoder = None;
        let mut matched = false;
        if !input.next(|bytes, last| {
            if scan.cancelled.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            fragment_offset += bytes.len() as u64;
            if !last {
                scan.record(fragment_offset, None);
            }
            if matched {
                return Ok(());
            }
            if last && decoder.is_none() {
                let (line, _) = encoding.decode_without_bom_handling(bytes);
                let line = if row == 0 {
                    line.trim_start_matches('\u{feff}')
                } else {
                    &line
                };
                matched = matcher.matches(line, &mut scratch);
            } else {
                let decoder =
                    decoder.get_or_insert_with(|| encoding.new_decoder_without_bom_handling());
                decoded.clear();
                decoded.reserve(decoder.max_utf8_buffer_length(bytes.len()).unwrap());
                let (_, _, _) = decoder.decode_to_string(bytes, &mut decoded, last);
                matched = matcher.fragment_matches(&decoded, &mut scratch, &mut overlap);
            }
            Ok(())
        })? {
            break;
        }
        overlap.clear();
        scan.record(input.offset, matched.then_some(row));
        row += 1;
    }
    let current = input.file.metadata()?;
    if current.len() != metadata.len() || current.modified().ok() != metadata.modified().ok() {
        return Err(io::Error::other("필터 적용 중 파일이 변경되었습니다."));
    }
    Ok(())
}

pub fn search_file(
    path: &Path,
    encoding: &'static Encoding,
    query: &str,
    case_sensitive: bool,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<Vec<(u64, u64)>> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    if !case_sensitive {
        return search_case_insensitive(path, encoding, query, cancelled, progress);
    }
    let (encoded, _, _) = encoding.encode(query);
    let needle = encoded.into_owned();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let size = std::fs::metadata(path)?.len();
    let mut file = File::open(path)?;
    let mut buf = vec![0; SCAN_BYTES];
    let mut overlap = Vec::new();
    let mut offset = 0u64;
    let mut line = 0u64;
    let mut matches = Vec::new();
    let mut utf16le = false;
    let mut utf16be = false;
    let mut bom_checked = false;
    while !cancelled.load(Ordering::Acquire) {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut data = Vec::with_capacity(overlap.len() + n);
        data.extend_from_slice(&overlap);
        data.extend_from_slice(&buf[..n]);
        let base = offset.saturating_sub(overlap.len() as u64);
        let prefix_len = overlap.len();
        if !bom_checked {
            utf16le = data.starts_with(&[0xff, 0xfe]);
            utf16be = data.starts_with(&[0xfe, 0xff]);
            bom_checked = true;
        }
        let unit = if utf16le || utf16be { 2 } else { 1 };
        let is_final_chunk = offset + n as u64 == size;
        let mut newline_positions = Vec::new();
        let mut at = if (utf16le || utf16be) && !base.is_multiple_of(2) {
            1
        } else {
            0
        };
        while at + unit <= data.len() {
            if let Some(break_len) = line_break_len(&data, at, utf16le, utf16be, is_final_chunk) {
                if at + break_len > prefix_len {
                    newline_positions.push(at);
                }
                at += break_len;
            } else {
                if at + unit == data.len()
                    && line_code_unit(&data, at, utf16le, utf16be) == Some(0x0d)
                    && !is_final_chunk
                {
                    break;
                }
                at += unit;
            }
        }
        let max_at = data.len().saturating_sub(needle.len());
        let mut cursor = 0;
        while cursor <= max_at {
            if (!(utf16le || utf16be) || cursor.is_multiple_of(2))
                && data[cursor..cursor + needle.len()] == needle
                && cursor + needle.len() > prefix_len
            {
                let absolute = base + cursor as u64;
                let match_line = line
                    + newline_positions
                        .iter()
                        .take_while(|at| **at < cursor)
                        .count() as u64;
                if matches.len() < MAX_SEARCH_RESULTS {
                    matches.push((match_line, absolute));
                }
                cursor += needle.len().max(1);
            } else {
                cursor += 1;
            }
        }
        line += newline_positions.len() as u64;
        let mut keep = needle.len().saturating_sub(1).max(unit * 2);
        if (utf16le || utf16be) && !keep.is_multiple_of(2) {
            keep += 1;
        }
        overlap.clear();
        if keep > 0 {
            overlap.extend_from_slice(&data[data.len().saturating_sub(keep)..]);
        }
        offset += n as u64;
        progress(offset, size);
    }
    Ok(matches)
}

fn search_case_insensitive(
    path: &Path,
    encoding: &'static Encoding,
    query: &str,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<Vec<(u64, u64)>> {
    let needle = query.to_lowercase();
    let size = std::fs::metadata(path)?.len();
    let mut file = File::open(path)?;
    let mut decoder = encoding.new_decoder_without_bom_handling();
    let mut bytes = vec![0; SCAN_BYTES];
    let mut carry = String::new();
    let mut line_before = 0u64;
    let mut offset = 0u64;
    let mut matches = Vec::new();
    let carry_chars = needle.chars().count().saturating_sub(1);

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let count = file.read(&mut bytes)?;
        let last = count == 0;
        let mut decoded = String::with_capacity(count.saturating_mul(4));
        let (_, _, _) = decoder.decode_to_string(&bytes[..count], &mut decoded, last);
        let lowered = decoded.to_lowercase();
        let prefix_len = carry.len();
        let previous_newlines = count_text_line_breaks(&carry);
        let mut text = std::mem::take(&mut carry);
        text.push_str(&lowered);
        if !needle.is_empty() && text.len() >= needle.len() {
            let mut cursor = 0;
            while let Some(relative) = text[cursor..].find(&needle) {
                let start = cursor + relative;
                let end = start + needle.len();
                if end > prefix_len && matches.len() < MAX_SEARCH_RESULTS {
                    let preceding = count_text_line_breaks(&text[..start]);
                    let match_line = line_before.saturating_sub(previous_newlines) + preceding;
                    matches.push((
                        match_line,
                        offset.saturating_sub(prefix_len as u64) + start as u64,
                    ));
                }
                cursor = end.max(start + 1);
                if cursor >= text.len() {
                    break;
                }
            }
        }
        line_before += count_text_line_breaks(&lowered);
        let keep_from = text
            .char_indices()
            .rev()
            .nth(carry_chars)
            .map(|(index, _)| index)
            .unwrap_or(0);
        carry = text[keep_from..].to_string();
        offset += count as u64;
        progress(offset, size);
        if last {
            break;
        }
    }
    Ok(matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::{Matcher, Results, Scan};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("winfinder-large-text-{name}-{stamp}.txt"));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn index(path: &Path) -> LineIndex {
        let mut index = LineIndex::new(std::fs::metadata(path).unwrap().len());
        build_index(path, &mut index, &AtomicBool::new(false), |_| {}).unwrap();
        index
    }

    #[test]
    fn filters_whole_lines_including_split_keywords_and_legacy_encodings() {
        let long = format!("{}ErRoR", "x".repeat(65_533));
        let text = format!("skip\r\n{long}\r한글 Ä\nlast é\r\n");
        let utf16: Vec<_> = [0xff, 0xfe]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let legacy = b"skip\r\nERROR\rlast \xE9\r\n";
        for (bytes, encoding, expected) in [
            (text.as_bytes(), encoding_rs::UTF_8, &[1, 2, 3][..]),
            (utf16.as_slice(), encoding_rs::UTF_16LE, &[1, 2, 3][..]),
            (legacy.as_slice(), encoding_rs::WINDOWS_1252, &[1, 2][..]),
        ] {
            let file = TempFile::new("filter", bytes);
            let matcher =
                Matcher::new(&["error".into(), "한글".into(), "É".into()], false).unwrap();
            let results = Mutex::new(Results::default());
            let cancel = AtomicBool::new(false);
            let mut notify = || {};
            let mut scan = Scan::new(&results, &cancel, &mut notify);
            let result = filter_lines(&file.0, encoding, &matcher, &mut scan);
            scan.finish(result);
            let results = results.into_inner().unwrap();
            assert!(results.complete && results.error.is_none());
            assert_eq!(results.count, expected.len());
            assert_eq!(results.page(0, 10), expected);
            let source = Mutex::new(index(&file.0));
            let rows = read_filtered_lines(&file.0, encoding, &source, expected, &cancel).unwrap();
            assert_eq!(rows.last().unwrap().1, "last é");
        }
    }

    #[test]
    fn indexes_and_reads_lf_crlf_and_empty_files() {
        let file = TempFile::new("lines", b"one\r\ntwo\nthree");
        let file_index = index(&file.0);
        assert_eq!(file_index.line_count, 3);
        let lines = read_lines(&file.0, encoding_rs::UTF_8, &file_index, 1, 2).unwrap();
        assert_eq!(lines, vec![(1, "two".into()), (2, "three".into())]);

        let empty = TempFile::new("empty", b"");
        let empty_index = index(&empty.0);
        assert_eq!(empty_index.line_count, 1);
        assert_eq!(
            read_lines(&empty.0, encoding_rs::UTF_8, &empty_index, 0, 1).unwrap()[0].1,
            ""
        );

        let classic_mac = TempFile::new("cr-only", b"first\rsecond\rthird");
        let classic_index = index(&classic_mac.0);
        let lines = read_lines(&classic_mac.0, encoding_rs::UTF_8, &classic_index, 0, 3).unwrap();
        assert_eq!(
            lines,
            vec![
                (0, "first".into()),
                (1, "second".into()),
                (2, "third".into())
            ]
        );
    }

    #[test]
    fn search_finds_matches_across_chunk_boundaries_and_tracks_lines() {
        let mut bytes = vec![b'x'; SCAN_BYTES - 2];
        bytes.extend_from_slice(b"XYZ\nsecond XYZ\n");
        let file = TempFile::new("boundary", &bytes);
        let results = search_file(
            &file.0,
            encoding_rs::UTF_8,
            "XYZ",
            true,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            results.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }

    #[test]
    fn case_insensitive_search_handles_non_ascii_text() {
        let file = TempFile::new("unicode-search", "Äpfel\nstraße".as_bytes());
        let results = search_file(
            &file.0,
            encoding_rs::UTF_8,
            "äPFEL",
            false,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            results.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
            vec![0]
        );
    }

    #[test]
    fn reads_utf16le_lines() {
        let mut bytes = vec![0xff, 0xfe];
        for unit in "첫째\r\n둘째".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let file = TempFile::new("utf16", &bytes);
        let file_index = index(&file.0);
        let lines = read_lines(&file.0, encoding_rs::UTF_16LE, &file_index, 0, 2).unwrap();
        assert_eq!(lines[0].1, "첫째");
        assert_eq!(lines[1].1, "둘째");
    }

    #[test]
    fn seeks_to_lines_after_sparse_index_checkpoints() {
        let contents = (0..700)
            .map(|line| format!("line-{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let file = TempFile::new("checkpoints", contents.as_bytes());
        let file_index = index(&file.0);
        assert!(file_index.checkpoints.len() >= 3);
        let lines = read_lines(&file.0, encoding_rs::UTF_8, &file_index, 513, 2).unwrap();
        assert_eq!(
            lines,
            vec![(513, "line-513".into()), (514, "line-514".into())]
        );
    }

    #[test]
    fn does_not_double_count_crlf_split_at_index_chunk_boundary() {
        let mut contents = vec![b'x'; SCAN_BYTES - 1];
        contents.extend_from_slice(b"\r\nend");
        let file = TempFile::new("split-crlf", &contents);
        let file_index = index(&file.0);
        assert_eq!(file_index.line_count, 2);
        assert_eq!(
            read_lines(&file.0, encoding_rs::UTF_8, &file_index, 1, 1).unwrap(),
            vec![(1, "end".into())]
        );
    }
}
