use aho_corasick::{AhoCorasick, AhoCorasickKind};
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const BLOCK_ROWS: usize = 4096;
const BATCH_ROWS: usize = 4096;

pub fn terms(input: &str) -> Result<Vec<String>, &'static str> {
    let terms: Vec<_> = input
        .split(',')
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect();
    if terms.len() > 10 {
        return Err("검색어는 최대 10개까지 입력할 수 있습니다.");
    }
    Ok(terms)
}

pub struct Matcher {
    patterns: AhoCorasick,
    case_sensitive: bool,
    overlap: usize,
}

impl Matcher {
    pub fn new(terms: &[String], case_sensitive: bool) -> io::Result<Self> {
        let patterns: Vec<_> = terms
            .iter()
            .map(|term| {
                if case_sensitive {
                    term.clone()
                } else {
                    lowercase(term)
                }
            })
            .collect();
        let kind = if patterns.iter().map(String::len).sum::<usize>() <= 4096 {
            AhoCorasickKind::DFA
        } else {
            AhoCorasickKind::NoncontiguousNFA
        };
        Ok(Self {
            overlap: patterns
                .iter()
                .map(String::len)
                .max()
                .unwrap_or(0)
                .saturating_sub(1),
            patterns: AhoCorasick::builder()
                .kind(Some(kind))
                .ascii_case_insensitive(!case_sensitive)
                .build(patterns)
                .map_err(io::Error::other)?,
            case_sensitive,
        })
    }

    pub fn matches(&self, line: &str, scratch: &mut String) -> bool {
        self.patterns.is_match(self.normalize(line, scratch))
    }

    pub fn first_match(&self, line: &str, scratch: &mut String) -> Option<std::ops::Range<usize>> {
        let found = self.patterns.find(self.normalize(line, scratch))?;
        if self.case_sensitive || line.is_ascii() {
            return Some(found.start()..found.end());
        }
        let mut byte = 0;
        let mut start = None;
        for (index, ch) in line.char_indices() {
            byte += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
            if start.is_none() && byte > found.start() {
                start = Some(index);
            }
            if byte >= found.end() {
                return Some(start?..index + ch.len_utf8());
            }
        }
        None
    }

    pub(crate) fn matches_ascii(&self, line: &str) -> bool {
        self.patterns.is_match(line)
    }

    fn normalize<'a>(&self, text: &'a str, scratch: &'a mut String) -> &'a str {
        if self.case_sensitive || text.is_ascii() {
            text
        } else {
            scratch.clear();
            scratch.extend(text.chars().flat_map(char::to_lowercase));
            scratch
        }
    }

    pub(crate) fn fragment_matches(
        &self,
        text: &str,
        scratch: &mut String,
        overlap: &mut Vec<u8>,
    ) -> bool {
        overlap.extend_from_slice(self.normalize(text, scratch).as_bytes());
        let matched = self.patterns.is_match(overlap.as_slice());
        if overlap.len() > self.overlap {
            let start = overlap.len() - self.overlap;
            overlap.copy_within(start.., 0);
            overlap.truncate(self.overlap);
        }
        matched
    }
}

fn lowercase(text: &str) -> String {
    text.chars().flat_map(char::to_lowercase).collect()
}

enum Offsets {
    Sparse(Vec<u16>),
    Dense(Box<[u64; BLOCK_ROWS / 64]>),
    Full,
}

struct Block {
    source: usize,
    rank: usize,
    len: usize,
    offsets: Offsets,
}

impl Block {
    fn push(&mut self, row: usize) {
        let at = row - self.source;
        self.len += 1;
        match &mut self.offsets {
            Offsets::Sparse(rows) => {
                rows.push(at as u16);
                if rows.len() == 256 {
                    let mut words = Box::new([0; BLOCK_ROWS / 64]);
                    for &offset in rows.iter() {
                        let offset = usize::from(offset);
                        words[offset / 64] |= 1 << (offset % 64);
                    }
                    self.offsets = Offsets::Dense(words);
                }
            }
            Offsets::Dense(words) => words[at / 64] |= 1 << (at % 64),
            Offsets::Full => unreachable!(),
        }
        if self.len == BLOCK_ROWS {
            self.offsets = Offsets::Full;
        }
    }

    fn collect(&self, mut skip: usize, limit: usize, rows: &mut Vec<usize>) {
        match &self.offsets {
            Offsets::Sparse(offsets) => rows.extend(
                offsets[skip..]
                    .iter()
                    .take(limit)
                    .map(|&at| self.source + usize::from(at)),
            ),
            Offsets::Full => rows.extend((self.source + skip..self.source + self.len).take(limit)),
            Offsets::Dense(words) => {
                let end = rows.len() + limit;
                for (word_no, &word) in words.iter().enumerate() {
                    let count = word.count_ones() as usize;
                    if skip >= count {
                        skip -= count;
                        continue;
                    }
                    let mut remaining = word;
                    while remaining != 0 && rows.len() < end {
                        if skip == 0 {
                            rows.push(
                                self.source + word_no * 64 + remaining.trailing_zeros() as usize,
                            );
                        } else {
                            skip -= 1;
                        }
                        remaining &= remaining - 1;
                    }
                    if rows.len() == end {
                        break;
                    }
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Results {
    blocks: Vec<Block>,
    pub count: usize,
    pub scanned: u64,
    pub complete: bool,
    pub error: Option<String>,
}

impl Results {
    fn push(&mut self, row: usize) {
        let source = row / BLOCK_ROWS * BLOCK_ROWS;
        if self
            .blocks
            .last()
            .is_none_or(|block| block.source != source)
        {
            self.blocks.push(Block {
                source,
                rank: self.count,
                len: 0,
                offsets: Offsets::Sparse(Vec::new()),
            });
        }
        self.blocks.last_mut().unwrap().push(row);
        self.count += 1;
    }

    pub fn page(&self, first: usize, count: usize) -> Vec<usize> {
        let count = count.min(self.count.saturating_sub(first));
        let mut rows = Vec::with_capacity(count);
        if count == 0 {
            return rows;
        }
        let block = self.blocks.partition_point(|block| block.rank <= first) - 1;
        for entry in &self.blocks[block..] {
            entry.collect(
                first.saturating_sub(entry.rank),
                count - rows.len(),
                &mut rows,
            );
            if rows.len() == count {
                break;
            }
        }
        rows
    }

    pub fn contains(&self, row: usize) -> bool {
        let source = row / BLOCK_ROWS * BLOCK_ROWS;
        let Ok(at) = self
            .blocks
            .binary_search_by_key(&source, |block| block.source)
        else {
            return false;
        };
        let offset = row - source;
        match &self.blocks[at].offsets {
            Offsets::Sparse(rows) => rows.binary_search(&(offset as u16)).is_ok(),
            Offsets::Dense(words) => words[offset / 64] & (1 << (offset % 64)) != 0,
            Offsets::Full => true,
        }
    }
}

pub struct Scan<'a> {
    shared: &'a Mutex<Results>,
    pub cancelled: &'a AtomicBool,
    notify: &'a mut dyn FnMut(),
    pending: Vec<usize>,
    scanned: u64,
    since_check: usize,
    first_result: bool,
    last_update: Instant,
}

impl<'a> Scan<'a> {
    pub fn new(
        shared: &'a Mutex<Results>,
        cancelled: &'a AtomicBool,
        notify: &'a mut dyn FnMut(),
    ) -> Self {
        Self {
            shared,
            cancelled,
            notify,
            pending: Vec::with_capacity(BATCH_ROWS),
            scanned: 0,
            since_check: 0,
            first_result: true,
            last_update: Instant::now(),
        }
    }

    pub fn record(&mut self, bytes: u64, matched: Option<usize>) {
        self.scanned = bytes;
        self.since_check += 1;
        if let Some(row) = matched {
            self.pending.push(row);
        }
        let first = self.first_result && matched.is_some();
        if first || self.since_check >= 1024 || self.pending.len() == BATCH_ROWS {
            self.since_check = 0;
            let notify = first || self.last_update.elapsed() >= Duration::from_millis(80);
            if notify || self.pending.len() == BATCH_ROWS {
                self.publish(None);
            }
            if notify {
                self.first_result &= !first;
                self.last_update = Instant::now();
                (self.notify)();
            }
        }
    }

    pub fn finish(mut self, result: io::Result<()>) {
        if !self.cancelled.load(Ordering::Relaxed) {
            self.publish(Some(result));
            (self.notify)();
        }
    }

    fn publish(&mut self, result: Option<io::Result<()>>) {
        let mut shared = self.shared.lock().unwrap();
        for row in self.pending.drain(..) {
            shared.push(row);
        }
        shared.scanned = self.scanned;
        if let Some(result) = result {
            shared.complete = true;
            shared.error = result.err().map(|error| error.to_string());
        }
    }
}

pub fn text_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive(['\r', '\n'])
        .scan(false, |was_cr, raw| {
            let skip = *was_cr && raw == "\n";
            *was_cr = raw.ends_with('\r');
            Some((!skip).then(|| raw.trim_end_matches(['\r', '\n'])))
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_terms_and_matches_literals_case_insensitively() {
        assert_eq!(
            terms(" , ERROR, 한글, Ä , ").unwrap(),
            ["ERROR", "한글", "Ä"]
        );
        assert!(terms(&["x"; 10].join(",")).is_ok());
        assert!(terms(&["x"; 11].join(",")).is_err());
        let terms = terms("ERROR,한글,Ä,.").unwrap();
        let matcher = Matcher::new(&terms, false).unwrap();
        let mut scratch = String::new();
        for line in ["error", "한글", "ää", "."] {
            assert!(matcher.matches(line, &mut scratch));
        }
        assert!(!matcher.matches("other", &mut scratch));
        assert!(
            !Matcher::new(&terms, true)
                .unwrap()
                .matches("error", &mut scratch)
        );
        assert_eq!(
            text_lines("a\r\n\r\nb\rc\n").collect::<Vec<_>>(),
            ["a", "", "b", "c"]
        );
    }

    #[test]
    fn reads_ranks_across_sparse_dense_and_full_blocks() {
        let mut index = Results::default();
        let expected: Vec<_> = [1, 5]
            .into_iter()
            .chain((BLOCK_ROWS..BLOCK_ROWS * 2).step_by(3))
            .chain(BLOCK_ROWS * 3..BLOCK_ROWS * 4)
            .collect();
        for &row in &expected {
            index.push(row);
        }
        for start in [0, 1, 2, 200, 1300, expected.len() - 1, expected.len()] {
            assert_eq!(
                index.page(start, 300),
                expected[start..]
                    .iter()
                    .take(300)
                    .copied()
                    .collect::<Vec<_>>()
            );
        }
        for row in 0..BLOCK_ROWS * 5 {
            assert_eq!(index.contains(row), expected.binary_search(&row).is_ok());
        }
    }
}
