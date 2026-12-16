use crate::filter::{Results, Scan};
use memchr::memmem::Finder;
use std::io::{self, Read};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const BLOCK_BYTES: usize = 64 * 1024;

pub fn parse_pattern(input: &str) -> Result<Vec<u8>, &'static str> {
    let mut pattern = Vec::new();
    for part in input.split_ascii_whitespace() {
        if !part.len().is_multiple_of(2) || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("HEX는 두 자리씩 입력하세요. 예: 4D 5A");
        }
        for index in (0..part.len()).step_by(2) {
            pattern.push(u8::from_str_radix(&part[index..index + 2], 16).unwrap());
        }
    }
    if pattern.is_empty() {
        return Err("검색할 HEX 바이트를 입력하세요.");
    }
    Ok(pattern)
}

pub fn find(
    mut reader: impl Read,
    start: u64,
    pattern: &[u8],
    cancelled: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> io::Result<Results> {
    if pattern.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "비어 있는 바이트열입니다.",
        ));
    }
    let finder = Finder::new(pattern);
    let mut buffer = vec![0; BLOCK_BYTES + pattern.len() - 1];
    let mut carry = 0;
    let mut position = start;
    let results = Mutex::new(Results::default());
    let mut notify = || {};
    let mut scan = Scan::new(&results, cancelled, &mut notify);
    while !cancelled.load(Ordering::Relaxed) {
        let read = match reader.read(&mut buffer[carry..carry + BLOCK_BYTES]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if read == 0 {
            break;
        }
        let base = position - carry as u64;
        position += read as u64;
        let end = carry + read;
        let mut from = 0;
        while !cancelled.load(Ordering::Relaxed) {
            let Some(relative) = finder.find(&buffer[from..end]) else {
                break;
            };
            let found = from + relative;
            let offset = usize::try_from(base + found as u64)
                .map_err(|_| io::Error::other("파일 오프셋 범위를 초과했습니다."))?;
            scan.record(position, Some(offset));
            from = found + 1;
        }
        carry = end.min(pattern.len() - 1);
        buffer.copy_within(end - carry..end, 0);
        progress(position);
    }
    scan.record(position, None);
    scan.finish(Ok(()));
    Ok(results.into_inner().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_and_finds_overlapping_matches_across_reads_and_past_four_gib() {
        assert_eq!(parse_pattern("4d 5A").unwrap(), [0x4D, 0x5A]);
        assert_eq!(parse_pattern("4D5a").unwrap(), [0x4D, 0x5A]);
        for invalid in ["", "4", "4 D", "4Z", "0x4d", "한글"] {
            assert!(parse_pattern(invalid).is_err(), "{invalid}");
        }
        let mut bytes = vec![0; BLOCK_BYTES - 1];
        bytes.extend(b"ABABA");
        let start = 1_u64 << 32;
        let cancel = AtomicBool::new(false);
        let matches = find(bytes.as_slice(), start, b"ABA", &cancel, |_| {}).unwrap();
        assert_eq!(
            matches.page(0, 10),
            [
                (start + BLOCK_BYTES as u64 - 1) as usize,
                (start + BLOCK_BYTES as u64 + 1) as usize,
            ]
        );
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(
            find(bytes.as_slice(), 0, b"ABA", &cancel, |_| {})
                .unwrap()
                .count,
            0
        );
    }
}
