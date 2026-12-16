//! S/PDIF transport. Each stereo PCM frame carries four unchanged bytes.

use super::wave::{self, MARKER_SAMPLES, Recording, WINDOW};
use super::{HEADER_SIZE, MAX_CIPHERTEXT, Progress, TAG_SIZE, percent, wav_error};
use hound::WavWriter;
use reed_solomon::{Decoder, Encoder};
use std::fs::File;
use std::io::{BufWriter, Seek, Write};

pub const CHANNELS: u16 = 2;
pub const BYTES_PER_FRAME: usize = 2 * CHANNELS as usize;
const SYNC: [i16; 8] = [23111, -15724, 9437, -29571, -8119, 27217, -19363, 6149];
const SYNC_FRAMES: usize = SYNC.len() / CHANNELS as usize;
const PARITY_BYTES: usize = 2;
const PARITY_FRAMES: usize = PARITY_BYTES;
const DATA_FRAMES: usize = 255 - PARITY_FRAMES;
pub(super) const BLOCK_DATA: usize = DATA_FRAMES * BYTES_PER_FRAME;
const BLOCK_SIZE: usize = (DATA_FRAMES + PARITY_FRAMES) * BYTES_PER_FRAME;
const LENGTH_FRAMES: usize = 1 + PARITY_FRAMES;
pub(super) const PREFIX_FRAMES: usize = SYNC_FRAMES + LENGTH_FRAMES;
const ALIGNMENT_WINDOW: usize = 2 * WINDOW;
const PCM_DAMAGE: &str =
    "S/PDIF PCM 데이터의 오류 정정 범위를 초과했습니다. 녹음 설정과 신호를 확인하세요.";

pub fn frame_count(envelope_bytes: usize) -> usize {
    2 * MARKER_SAMPLES + PREFIX_FRAMES + body_frames(envelope_bytes)
}

fn body_frames(bytes: usize) -> usize {
    bytes.div_ceil(BYTES_PER_FRAME) + bytes.div_ceil(BLOCK_DATA) * PARITY_FRAMES
}

pub fn encode(
    file: &mut File,
    data: &[u8],
    update: &mut impl FnMut(Progress),
) -> Result<(), String> {
    let mut writer =
        wave::writer(BufWriter::with_capacity(128 * 1024, file), CHANNELS).map_err(wav_error)?;
    wave::write_marker(&mut writer, false).map_err(wav_error)?;
    wave::write_samples(&mut writer, &SYNC).map_err(wav_error)?;

    let encoder = Encoder::new(PARITY_BYTES);
    write_block(&mut writer, &(data.len() as u32).to_le_bytes(), &encoder).map_err(wav_error)?;
    let blocks = data.len().div_ceil(BLOCK_DATA);
    for (index, block) in data.chunks(BLOCK_DATA).enumerate() {
        write_block(&mut writer, block, &encoder).map_err(wav_error)?;
        update(Progress::Encrypting(percent(index + 1, blocks)));
    }

    wave::write_marker(&mut writer, true).map_err(wav_error)?;
    writer.finalize().map_err(wav_error)
}

fn write_block(
    writer: &mut WavWriter<impl Write + Seek>,
    data: &[u8],
    encoder: &Encoder,
) -> hound::Result<()> {
    let padded = data.len().next_multiple_of(BYTES_PER_FRAME);
    let mut bytes = [0; BLOCK_SIZE];
    bytes[..data.len()].copy_from_slice(data);

    // The four byte positions of a stereo frame belong to independent codewords.
    // Two parity bytes in each lane can correct one corrupted stereo frame.
    let mut lane = [0; DATA_FRAMES];
    for column in 0..BYTES_PER_FRAME {
        let length = padded / BYTES_PER_FRAME;
        for (byte, &value) in lane[..length]
            .iter_mut()
            .zip(bytes[column..padded].iter().step_by(BYTES_PER_FRAME))
        {
            *byte = value;
        }
        let encoded = encoder.encode(&lane[..length]);
        for (index, &parity) in encoded.ecc().iter().enumerate() {
            bytes[padded + index * BYTES_PER_FRAME + column] = parity;
        }
    }

    let output = &bytes[..padded + PARITY_FRAMES * BYTES_PER_FRAME];
    let mut samples = writer.get_i16_writer((output.len() / 2) as u32);
    for pair in output.chunks_exact(2) {
        samples.write_sample(i16::from_le_bytes([pair[0], pair[1]]));
    }
    samples.flush()
}

pub fn decode(
    recording: &mut Recording,
    start_hint: usize,
    end_hint: usize,
    update: &mut impl FnMut(Progress),
) -> Result<Vec<u8>, String> {
    if recording.channels != CHANNELS as usize {
        return Err("S/PDIF 복원에는 48 kHz, 16비트 스테레오 PCM WAV가 필요합니다.".to_owned());
    }

    let sync = find_sync(recording, start_hint, end_hint)?;
    let available_frames = recording.len;
    let mut samples = recording
        .pcm_samples(sync + SYNC_FRAMES)
        .map_err(wav_error)?;
    let decoder = Decoder::new(PARITY_BYTES);
    let mut length_bytes = [0; 4];
    read_block(&mut samples, &decoder, &mut length_bytes)?;
    let length = u32::from_le_bytes(length_bytes) as usize;
    if !(HEADER_SIZE + TAG_SIZE + 4..=HEADER_SIZE + MAX_CIPHERTEXT).contains(&length) {
        return Err(PCM_DAMAGE.to_owned());
    }
    let data_end = sync + PREFIX_FRAMES + body_frames(length);
    if data_end > available_frames || data_end.abs_diff(end_hint) > ALIGNMENT_WINDOW {
        return Err(PCM_DAMAGE.to_owned());
    }

    let mut data = vec![0; length];
    let blocks = length.div_ceil(BLOCK_DATA);
    for (index, block) in data.chunks_mut(BLOCK_DATA).enumerate() {
        read_block(&mut samples, &decoder, block)?;
        update(Progress::Recovering(percent(index + 1, blocks)));
    }
    Ok(data)
}

fn find_sync(
    recording: &mut Recording,
    start_hint: usize,
    end_hint: usize,
) -> Result<usize, String> {
    let left = start_hint.saturating_sub(ALIGNMENT_WINDOW);
    let right = (start_hint + ALIGNMENT_WINDOW + SYNC_FRAMES)
        .min(end_hint + ALIGNMENT_WINDOW + SYNC_FRAMES)
        .min(recording.len);
    let near_start = recording
        .pcm_samples(left)
        .map_err(wav_error)?
        .take(right.saturating_sub(left) * CHANNELS as usize)
        .collect::<hound::Result<Vec<_>>>()
        .map_err(wav_error)?;

    // Correlate the exact digital sync word while allowing one faulty stereo frame.
    for (offset, samples) in near_start
        .windows(SYNC.len())
        .step_by(CHANNELS.into())
        .enumerate()
    {
        let errors = samples
            .chunks_exact(CHANNELS.into())
            .zip(SYNC.chunks_exact(CHANNELS.into()))
            .filter(|(actual, expected)| actual != expected)
            .count();
        if errors <= 1 {
            return Ok(left + offset);
        }
    }
    Err("S/PDIF PCM 데이터 시작을 찾지 못했습니다. 스테레오 채널과 샘플 값이 유지됐는지 확인하세요.".to_owned())
}

fn read_block(
    samples: &mut impl Iterator<Item = hound::Result<i16>>,
    decoder: &Decoder,
    data: &mut [u8],
) -> Result<(), String> {
    let padded = data.len().next_multiple_of(BYTES_PER_FRAME);
    let encoded_size = padded + PARITY_FRAMES * BYTES_PER_FRAME;
    let mut bytes = [0; BLOCK_SIZE];
    for pair in bytes[..encoded_size].chunks_exact_mut(2) {
        let value = samples.next().ok_or(PCM_DAMAGE)?.map_err(wav_error)?;
        pair.copy_from_slice(&value.to_le_bytes());
    }

    let mut lane = [0; DATA_FRAMES + PARITY_FRAMES];
    let length = encoded_size / BYTES_PER_FRAME;
    for column in 0..BYTES_PER_FRAME {
        let codeword = &mut lane[..length];
        for (byte, &value) in codeword
            .iter_mut()
            .zip(bytes[column..encoded_size].iter().step_by(BYTES_PER_FRAME))
        {
            *byte = value;
        }
        if decoder.is_corrupted(codeword) {
            let corrected = decoder.correct(codeword, None).map_err(|_| PCM_DAMAGE)?;
            for (byte, &value) in bytes[column..padded]
                .iter_mut()
                .step_by(BYTES_PER_FRAME)
                .zip(corrected.data())
            {
                *byte = value;
            }
        }
    }
    data.copy_from_slice(&bytes[..data.len()]);
    Ok(())
}
