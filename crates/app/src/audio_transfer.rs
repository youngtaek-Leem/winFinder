mod modem;
mod pcm;
mod wave;

#[cfg(test)]
mod tests;

use aes_gcm::{
    Aes128Gcm, Nonce, Tag,
    aead::{AeadInPlace, KeyInit},
};
use modem::{FRAME_BYTES, FRAME_SAMPLES, Modem};
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
#[cfg(test)]
use std::io::BufWriter;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use wave::{MARKER_SAMPLES, Recording, SAMPLE_RATE, WINDOW};
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const PCM_KEY_VERSION: u8 = 2;
const KEY_MAGIC: &[u8; 5] = b"WFKEY";
const MAGIC: &[u8; 4] = b"WFAV";
const KEY_SIZE: usize = 16;
const KEY_FILE_SIZE: usize = 5 + 1 + 8 + KEY_SIZE;
const MAX_KEY_FILE_SIZE: usize = 512;
const INVALID_KEY: &str = "키 파일에 두 자리 16진수 바이트가 16개 있어야 합니다.";
const HEADER_SIZE: usize = 4 + 1 + 8 + 12 + 4;
const TAG_SIZE: usize = 16;
const FRAME_HEADER_SIZE: usize = 16;
const MAX_BYTES: usize = 10 * 1024 * 1024;
const MAX_NAME_UNITS: usize = 255;
const SHARD_SIZE: usize = 1024;
const DATA_SHARDS: usize = 16;
const PARITY_SHARDS: usize = 4;
const SHARDS: usize = DATA_SHARDS + PARITY_SHARDS;
const GROUP_SIZE: usize = DATA_SHARDS * SHARD_SIZE;
const MAX_CIPHERTEXT: usize = 2 + 2 * MAX_NAME_UNITS + MAX_BYTES + TAG_SIZE;
const MAX_GROUPS: usize = (HEADER_SIZE + MAX_CIPHERTEXT).div_ceil(GROUP_SIZE);
const GROUP_SAMPLES: usize = SHARDS * FRAME_SAMPLES;
const MISSING_DATA: &str = "녹음 프레임이 손실되어 파일을 복원할 수 없습니다.";
const WRONG_KEY: &str = "이 녹음에 해당하는 키 파일이 아닙니다.";

#[derive(Debug)]
pub struct Estimate {
    pub seconds: u64,
    pub wav_bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Encrypting(u8),
    FindingStart,
    FindingEnd,
    Recovering(u8),
    Authenticating,
}

fn regular_file(path: &Path) -> Result<fs::Metadata, String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("파일에 접근할 수 없습니다. {error}"))?;
    if !metadata.is_file() {
        return Err("일반 파일 한 개를 선택하세요.".to_owned());
    }
    Ok(metadata)
}

pub fn estimate(source: &Path) -> Result<Estimate, String> {
    let size = regular_file(source)?.len();
    if size > MAX_BYTES as u64 {
        return Err("암호화할 원본 파일은 최대 10 MiB까지 지원합니다.".to_owned());
    }
    let name = source.file_name().ok_or("파일 이름을 읽을 수 없습니다.")?;
    let name = name_units(name);
    validate_name(&name)?;
    let envelope_bytes = HEADER_SIZE + 2 + 2 * name.len() + size as usize + TAG_SIZE;
    let samples = pcm::frame_count(envelope_bytes) as u64;
    Ok(Estimate {
        seconds: (samples + u64::from(SAMPLE_RATE / 2)) / u64::from(SAMPLE_RATE),
        wav_bytes: 44 + pcm::BYTES_PER_FRAME as u64 * samples,
    })
}

pub fn encrypt(
    source: &Path,
    key_path: &Path,
    mut update: impl FnMut(Progress),
) -> Result<PathBuf, String> {
    estimate(source)?;
    if key_path.exists() {
        return Err("키를 저장할 새 파일 이름을 선택하세요.".to_owned());
    }
    let mut random = Zeroizing::new([0; 8 + 12 + KEY_SIZE]);
    getrandom::fill(&mut *random)
        .map_err(|error| format!("보안 난수를 생성할 수 없습니다. {error}"))?;
    let (id, rest) = random.split_at(8);
    let id: [u8; 8] = id.try_into().unwrap();
    let (nonce, key) = rest.split_at(12);
    let nonce: &[u8; 12] = nonce.try_into().unwrap();

    let folder = source.parent().ok_or("원본 폴더를 확인할 수 없습니다.")?;
    let id_number = u64::from_be_bytes(id);
    let wav_path = folder.join(format!("winFinder-{id_number:016x}.wav"));
    let key_folder = key_path
        .parent()
        .ok_or("키 저장 폴더를 확인할 수 없습니다.")?;
    let mut key_file = temporary(key_folder)?;
    update(Progress::Encrypting(0));
    let envelope = seal(source, id, nonce, key)?;
    let mut wav = temporary(folder)?;
    pcm::encode(wav.as_file_mut(), &envelope, &mut update)?;
    wav.as_file().sync_all().map_err(io_error)?;

    for (index, byte) in key.iter().enumerate() {
        if index > 0 {
            key_file.write_all(b" ").map_err(io_error)?;
        }
        write!(key_file, "{byte:02X}").map_err(io_error)?;
    }
    key_file.write_all(b"\n").map_err(io_error)?;

    key_file.as_file().sync_all().map_err(io_error)?;
    key_file.persist_noclobber(key_path).map_err(|error| {
        format!(
            "키 파일을 저장할 수 없습니다. {} · {}",
            key_path.display(),
            error.error
        )
    })?;
    wav.persist_noclobber(&wav_path).map_err(|error| {
        format!(
            "WAV 저장 실패. 키 파일은 {}에 저장되었습니다. {}",
            key_path.display(),
            error.error
        )
    })?;
    Ok(wav_path)
}

fn seal(source: &Path, id: [u8; 8], nonce: &[u8; 12], key: &[u8]) -> Result<Vec<u8>, String> {
    let name = name_units(source.file_name().ok_or("파일 이름을 읽을 수 없습니다.")?);
    validate_name(&name)?;
    let file = File::open(source).map_err(io_error)?;
    let size = file
        .metadata()
        .map_err(io_error)?
        .len()
        .min(MAX_BYTES as u64);
    let mut payload = Zeroizing::new(Vec::with_capacity(2 + 2 * name.len() + size as usize));
    payload.extend_from_slice(&(name.len() as u16).to_le_bytes());
    for unit in name {
        payload.extend_from_slice(&unit.to_le_bytes());
    }
    let read = file
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut payload)
        .map_err(io_error)?;
    if read > MAX_BYTES {
        return Err("암호화할 원본 파일은 최대 10 MiB까지 지원합니다.".to_owned());
    }

    let mut envelope = Vec::with_capacity(HEADER_SIZE + payload.len() + TAG_SIZE);
    envelope.extend_from_slice(MAGIC);
    envelope.push(VERSION);
    envelope.extend_from_slice(&id);
    envelope.extend_from_slice(nonce);
    envelope.extend_from_slice(&((payload.len() + TAG_SIZE) as u32).to_le_bytes());

    let cipher = Aes128Gcm::new_from_slice(key).map_err(|_| WRONG_KEY)?;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(nonce), &envelope, &mut payload)
        .map_err(|_| "파일을 암호화할 수 없습니다.")?;
    envelope.extend_from_slice(&payload);
    envelope.extend_from_slice(&tag);
    Ok(envelope)
}

#[cfg(test)]
fn encode_legacy_wav(
    file: &mut File,
    id: [u8; 8],
    envelope: &[u8],
    update: &mut impl FnMut(Progress),
) -> Result<(), String> {
    let mut writer =
        wave::writer(BufWriter::with_capacity(128 * 1024, file), 1).map_err(wav_error)?;
    wave::write_marker(&mut writer, false).map_err(wav_error)?;
    let mut modem = Modem::new();
    let mut samples = Vec::with_capacity(FRAME_SAMPLES);
    let rs = ReedSolomon::new(DATA_SHARDS, PARITY_SHARDS).map_err(|error| error.to_string())?;
    let groups = envelope.len().div_ceil(GROUP_SIZE);
    for (group, data) in envelope.chunks(GROUP_SIZE).enumerate() {
        let mut shards = [[0; SHARD_SIZE]; SHARDS];
        for (shard, data) in shards.iter_mut().zip(data.chunks(SHARD_SIZE)) {
            shard[..data.len()].copy_from_slice(data);
        }
        rs.encode(&mut shards).map_err(|error| error.to_string())?;
        for (index, shard) in shards.iter().enumerate() {
            let frame = make_frame(id, group, index, shard);
            modem.encode(&frame, &mut samples);
            wave::write_samples(&mut writer, &samples).map_err(wav_error)?;
        }
        update(Progress::Encrypting(percent(group + 1, groups)));
    }
    wave::write_marker(&mut writer, true).map_err(wav_error)?;
    writer.finalize().map_err(wav_error)
}

#[cfg(test)]
fn make_frame(
    id: [u8; 8],
    group: usize,
    shard: usize,
    data: &[u8; SHARD_SIZE],
) -> [u8; FRAME_BYTES] {
    let mut frame = [0; FRAME_BYTES];
    frame[..8].copy_from_slice(&id);
    frame[8..12].copy_from_slice(&(group as u32).to_le_bytes());
    frame[12] = shard as u8;
    frame[13] = VERSION;
    frame[FRAME_HEADER_SIZE..FRAME_BYTES - 4].copy_from_slice(data);
    let crc = crc32fast::hash(&frame[..FRAME_BYTES - 4]);
    frame[FRAME_BYTES - 4..].copy_from_slice(&crc.to_le_bytes());
    frame
}

pub fn decrypt(
    source: &Path,
    key_path: &Path,
    destination: &Path,
    mut update: impl FnMut(Progress),
) -> Result<PathBuf, String> {
    let key_file = read_key(key_path)?;
    let mut recording = Recording::open(source)?;

    update(Progress::FindingStart);
    let start = recording
        .find_marker(false, recording.len)
        .map_err(wav_error)?
        .ok_or("녹음에서 시작 신호를 찾지 못했습니다.")?;
    update(Progress::FindingEnd);
    let end = recording
        .find_marker(true, start.edge + MARKER_SAMPLES)
        .map_err(wav_error)?
        .ok_or("녹음에서 종료 신호를 찾지 못했습니다.")?;
    let lower = start.edge + MARKER_SAMPLES;
    let upper = end.edge.saturating_sub(MARKER_SAMPLES);
    update(Progress::Recovering(0));
    let envelope = if let Some((VERSION, id)) = key_file.legacy_header {
        decode_legacy(&mut recording, start.channel, lower, upper, id, &mut update)?
    } else {
        pcm::decode(&mut recording, lower, upper, &mut update)?
    };

    update(Progress::Authenticating);
    let mut envelope = Zeroizing::new(envelope);
    let expected_id = key_file.legacy_header.map(|(_, id)| id);
    let (name, data) = open_envelope(&mut envelope, expected_id, &key_file.secret[..])?;
    save_recovered(destination, &name, data)
}

fn decode_legacy(
    recording: &mut Recording,
    channel: usize,
    lower: usize,
    upper: usize,
    id: [u8; 8],
    update: &mut impl FnMut(Progress),
) -> Result<Vec<u8>, String> {
    let span = upper
        .checked_sub(lower)
        .filter(|&span| span >= FRAME_SAMPLES / 2)
        .ok_or("녹음에서 파일 데이터 구간을 찾지 못했습니다.")?;
    if span > MAX_GROUPS * GROUP_SAMPLES + 2 * GROUP_SAMPLES {
        return Err("녹음의 데이터 구간이 최대 10 MiB 전송 길이를 초과합니다.".to_owned());
    }

    match decode_frames(recording, channel, lower, upper, id, update) {
        Err(error) if recording.channels == 2 && error != WRONG_KEY => {
            decode_frames(recording, 1 - channel, lower, upper, id, update).map_err(|_| error)
        }
        result => result,
    }
}

struct TransferKey {
    secret: Zeroizing<[u8; KEY_SIZE]>,
    legacy_header: Option<(u8, [u8; 8])>,
}

fn read_key(path: &Path) -> Result<TransferKey, String> {
    let file = File::open(path).map_err(|error| format!("키 파일을 열 수 없습니다. {error}"))?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_KEY_FILE_SIZE + 1));
    file.take((MAX_KEY_FILE_SIZE + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > MAX_KEY_FILE_SIZE {
        return Err(INVALID_KEY.to_owned());
    }

    let mut secret = Zeroizing::new([0; KEY_SIZE]);
    if bytes.starts_with(KEY_MAGIC) {
        if bytes.len() != KEY_FILE_SIZE || !matches!(bytes[5], VERSION | PCM_KEY_VERSION) {
            return Err("지원하지 않는 winFinder 키 파일입니다.".to_owned());
        }
        secret.copy_from_slice(&bytes[14..]);
        return Ok(TransferKey {
            secret,
            legacy_header: Some((bytes[5], bytes[6..14].try_into().unwrap())),
        });
    }

    let text = std::str::from_utf8(&bytes)
        .map_err(|_| INVALID_KEY)?
        .trim_start_matches('\u{feff}');
    let mut tokens = text.split_ascii_whitespace();
    for byte in secret.iter_mut() {
        let token = tokens.next().ok_or(INVALID_KEY)?;
        if token.len() != 2 || !token.bytes().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(INVALID_KEY.to_owned());
        }
        *byte = u8::from_str_radix(token, 16).map_err(|_| INVALID_KEY)?;
    }
    if tokens.next().is_some() {
        return Err(INVALID_KEY.to_owned());
    }
    Ok(TransferKey {
        secret,
        legacy_header: None,
    })
}

fn decode_frames(
    recording: &mut Recording,
    channel: usize,
    lower: usize,
    upper: usize,
    id: [u8; 8],
    update: &mut impl FnMut(Progress),
) -> Result<Vec<u8>, String> {
    let mut modem = Modem::new();
    let mut groups = Groups::new();
    let mut samples = [Vec::new(), Vec::new()];
    let mut center = lower;
    while center < upper + WINDOW {
        let mut next = center + FRAME_SAMPLES;
        // Try the expected clock position first. After a recorder discontinuity,
        // expand to a full frame interval so a shifted frame cannot fall between searches.
        for radius in [56, FRAME_SAMPLES / 2] {
            let offset = center.saturating_sub(radius);
            let end = recording.len.min(center + radius + FRAME_SAMPLES);
            recording
                .read(offset, end - offset, &mut samples)
                .map_err(wav_error)?;
            let read = &samples[channel];
            let Some(sync) = modem.find_frame(read, center - offset, radius) else {
                continue;
            };
            let frame = modem.decode(&read[sync..sync + FRAME_SAMPLES]);
            let checksum = crc32fast::hash(&frame[..FRAME_BYTES - 4]);
            if checksum.to_le_bytes() != frame[FRAME_BYTES - 4..] {
                continue;
            }
            if frame[..8] != id {
                return Err(WRONG_KEY.to_owned());
            }
            groups.push(&frame, id)?;
            next = offset + sync + FRAME_SAMPLES;
            break;
        }
        update(Progress::Recovering(percent(
            center.saturating_sub(lower),
            upper - lower,
        )));
        center = next;
    }
    groups.finish(id)
}

struct Groups {
    rs: ReedSolomon,
    data: Vec<u8>,
    index: usize,
    shards: [Option<Vec<u8>>; SHARDS],
    envelope_len: Option<usize>,
}

impl Groups {
    fn new() -> Self {
        Self {
            rs: ReedSolomon::new(DATA_SHARDS, PARITY_SHARDS).expect("valid fixed shard count"),
            data: Vec::new(),
            index: 0,
            shards: Default::default(),
            envelope_len: None,
        }
    }

    fn push(&mut self, frame: &[u8; FRAME_BYTES], id: [u8; 8]) -> Result<(), String> {
        let group = u32::from_le_bytes(frame[8..12].try_into().unwrap()) as usize;
        let shard = frame[12] as usize;
        if frame[13] != VERSION || frame[14..16] != [0, 0] {
            return Err("지원하지 않는 winFinder 오디오 전송 버전입니다.".to_owned());
        }
        if group >= MAX_GROUPS || shard >= SHARDS || group > self.index + 1 {
            return Err(MISSING_DATA.to_owned());
        }
        if group < self.index {
            return Ok(());
        }
        if group > self.index {
            self.flush(id)?;
            self.index = group;
            if self.envelope_len.is_some_and(|len| self.data.len() >= len) {
                return Err("녹음에 선언된 범위를 초과하는 프레임이 있습니다.".to_owned());
            }
        }
        if self.shards[shard].is_none() {
            self.shards[shard] = Some(frame[FRAME_HEADER_SIZE..FRAME_BYTES - 4].to_vec());
        }
        Ok(())
    }

    fn flush(&mut self, id: [u8; 8]) -> Result<(), String> {
        self.rs
            .reconstruct_data(&mut self.shards)
            .map_err(|_| MISSING_DATA)?;
        for shard in &mut self.shards[..DATA_SHARDS] {
            let shard = shard.take().ok_or(MISSING_DATA)?;
            self.data.extend_from_slice(&shard);
        }
        self.shards[DATA_SHARDS..].fill(None);
        if self.envelope_len.is_none() {
            self.envelope_len = Some(envelope_len(&self.data, Some(id))?);
        }
        Ok(())
    }

    fn finish(mut self, id: [u8; 8]) -> Result<Vec<u8>, String> {
        self.flush(id)?;
        let len = self.envelope_len.ok_or(MISSING_DATA)?;
        if self.data.len() < len {
            return Err(MISSING_DATA.to_owned());
        }
        self.data.truncate(len);
        Ok(self.data)
    }
}

fn envelope_len(data: &[u8], expected_id: Option<[u8; 8]>) -> Result<usize, String> {
    if data.len() < HEADER_SIZE || &data[..4] != MAGIC || data[4] != VERSION {
        return Err("지원하지 않는 winFinder 파일 전송 형식입니다.".to_owned());
    }
    if expected_id.is_some_and(|id| data[5..13] != id) {
        return Err(WRONG_KEY.to_owned());
    }
    let len = u32::from_le_bytes(data[25..29].try_into().unwrap()) as usize;
    if !(TAG_SIZE + 4..=MAX_CIPHERTEXT).contains(&len) {
        return Err("녹음에 기록된 암호문 길이가 올바르지 않습니다.".to_owned());
    }
    Ok(HEADER_SIZE + len)
}

fn open_envelope<'a>(
    envelope: &'a mut [u8],
    expected_id: Option<[u8; 8]>,
    key: &[u8],
) -> Result<(OsString, &'a [u8]), String> {
    let expected = envelope_len(envelope, expected_id)?;
    if expected != envelope.len() {
        return Err(MISSING_DATA.to_owned());
    }
    let (header, payload) = envelope.split_at_mut(HEADER_SIZE);
    let (body, tag) = payload.split_at_mut(payload.len() - TAG_SIZE);
    let cipher = Aes128Gcm::new_from_slice(key).map_err(|_| WRONG_KEY)?;
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(&header[13..25]),
            header,
            body,
            Tag::from_slice(tag),
        )
        .map_err(|_| "파일 인증에 실패했습니다. 키와 녹음이 일치하는지 확인하세요.")?;
    let name_len = u16::from_le_bytes([body[0], body[1]]) as usize;
    let data_offset = 2 + 2 * name_len;
    if data_offset > body.len() || body.len() - data_offset > MAX_BYTES {
        return Err("복원할 파일의 이름 또는 길이가 올바르지 않습니다.".to_owned());
    }
    let units: Vec<u16> = body[2..data_offset]
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    validate_name(&units)?;
    Ok((name_from_units(&units), &body[data_offset..]))
}

fn temporary(folder: &Path) -> Result<NamedTempFile, String> {
    NamedTempFile::new_in(folder).map_err(|error| {
        format!(
            "임시 파일을 만들 수 없습니다. {} · {error}",
            folder.display()
        )
    })
}

fn save_recovered(folder: &Path, name: &OsStr, data: &[u8]) -> Result<PathBuf, String> {
    let mut file = temporary(folder)?;
    file.write_all(data).map_err(io_error)?;
    file.as_file().sync_all().map_err(io_error)?;
    for index in 0..10_000 {
        let name = if index == 0 {
            name.to_owned()
        } else {
            numbered_name(name, index)
        };
        let path = folder.join(name);
        match file.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = error.file
            }
            Err(error) => return Err(io_error(error.error)),
        }
    }
    Err("복원 파일에 사용할 새 이름을 만들 수 없습니다.".to_owned())
}

fn numbered_name(name: &OsStr, index: usize) -> OsString {
    let path = Path::new(name);
    let mut stem = name_units(path.file_stem().unwrap_or(name));
    let suffix = name_units(OsStr::new(&format!(" ({index})")));
    let mut extension = path.extension().map(name_units).unwrap_or_default();
    trim_units(&mut extension, MAX_NAME_UNITS - suffix.len() - 2);
    trim_units(
        &mut stem,
        MAX_NAME_UNITS
            - suffix.len()
            - if extension.is_empty() {
                0
            } else {
                1 + extension.len()
            },
    );
    stem.extend(suffix);
    if !extension.is_empty() {
        stem.push(u16::from(b'.'));
        stem.extend(extension);
    }
    name_from_units(&stem)
}

fn trim_units(units: &mut Vec<u16>, limit: usize) {
    if units.len() > limit {
        let splits_surrogate = (0xd800..=0xdbff).contains(&units[limit - 1])
            && (0xdc00..=0xdfff).contains(&units[limit]);
        units.truncate(limit - usize::from(splits_surrogate));
    }
}

fn validate_name(units: &[u16]) -> Result<(), String> {
    let name = String::from_utf16_lossy(units);
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if units.is_empty()
        || units.len() > MAX_NAME_UNITS
        || reserved
        || name.ends_with([' ', '.'])
        || name.chars().any(|ch| {
            ch < ' ' || matches!(ch, '"' | '<' | '>' | '|' | ':' | '*' | '?' | '/' | '\\')
        })
    {
        return Err("복원할 수 없는 Windows 파일 이름입니다.".to_owned());
    }
    Ok(())
}

#[cfg(windows)]
fn name_units(name: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    name.encode_wide().collect()
}
#[cfg(windows)]
fn name_from_units(units: &[u16]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(units)
}
#[cfg(not(windows))]
fn name_units(name: &OsStr) -> Vec<u16> {
    name.to_string_lossy().encode_utf16().collect()
}
#[cfg(not(windows))]
fn name_from_units(units: &[u16]) -> OsString {
    String::from_utf16_lossy(units).into()
}

fn percent(done: usize, total: usize) -> u8 {
    (done.saturating_mul(100) / total.max(1)).min(100) as u8
}

fn io_error(error: std::io::Error) -> String {
    format!("파일 입출력 실패. {error}")
}

fn wav_error(error: hound::Error) -> String {
    format!("WAV 처리 실패. {error}")
}
