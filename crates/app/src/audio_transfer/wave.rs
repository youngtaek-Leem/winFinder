use hound::{SampleFormat, WavReader, WavSpec, WavWriter};
use std::fs::File;
use std::io::{BufReader, Seek, Write};
use std::path::Path;

pub const SAMPLE_RATE: u32 = 48_000;
const START_TONES: [u32; 3] = [950, 1450, 2050];
const END_TONES: [u32; 3] = [1100, 1650, 2300];
pub const MARKER_SAMPLES: usize = SAMPLE_RATE as usize * 3;
pub const WINDOW: usize = SAMPLE_RATE as usize / 50;
const SPEC: WavSpec = WavSpec {
    channels: 1,
    sample_rate: SAMPLE_RATE,
    bits_per_sample: 16,
    sample_format: SampleFormat::Int,
};

pub fn writer<W: Write + Seek>(output: W, channels: u16) -> hound::Result<WavWriter<W>> {
    WavWriter::new(output, WavSpec { channels, ..SPEC })
}

pub fn write_samples<W: Write + Seek>(
    writer: &mut WavWriter<W>,
    samples: &[i16],
) -> hound::Result<()> {
    let mut block = writer.get_i16_writer(samples.len() as u32);
    for &sample in samples {
        block.write_sample(sample);
    }
    block.flush()
}

pub fn write_marker<W: Write + Seek>(writer: &mut WavWriter<W>, end: bool) -> hound::Result<()> {
    let tones = if end { END_TONES } else { START_TONES };
    let fade = (SAMPLE_RATE / 200) as f32;
    let channels = usize::from(writer.spec().channels);
    let mut samples = vec![0; SAMPLE_RATE as usize * channels];
    for tone in tones {
        for (index, frame) in samples.chunks_exact_mut(channels).enumerate() {
            let envelope = (index.min(SAMPLE_RATE as usize - index - 1) as f32 / fade).min(1.0);
            let phase =
                std::f64::consts::TAU * f64::from(tone) * index as f64 / f64::from(SAMPLE_RATE);
            frame.fill((16_000.0 * envelope * phase.sin() as f32).round() as i16);
        }
        write_samples(writer, &samples)?;
    }
    Ok(())
}

pub struct Recording {
    wav: WavReader<BufReader<File>>,
    pub channels: usize,
    pub len: usize,
}

#[derive(Clone, Copy)]
pub struct Marker {
    pub edge: usize,
    pub channel: usize,
    score: f32,
}

impl Recording {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|error| format!("녹음 파일을 열 수 없습니다. {error}"))?;
        let wav = WavReader::new(BufReader::with_capacity(128 * 1024, file))
            .map_err(|error| format!("지원하지 않는 WAV 형식입니다. {error}"))?;
        let spec = wav.spec();
        if spec.sample_rate != SAMPLE_RATE
            || spec.bits_per_sample != 16
            || spec.sample_format != SampleFormat::Int
            || !matches!(spec.channels, 1 | 2)
        {
            return Err("48 kHz, 16비트 모노 또는 스테레오 PCM WAV를 선택하세요.".to_owned());
        }
        let len = wav.duration() as usize;
        Ok(Self {
            wav,
            channels: spec.channels.into(),
            len,
        })
    }

    pub fn pcm_samples(
        &mut self,
        start: usize,
    ) -> hound::Result<impl Iterator<Item = hound::Result<i16>> + '_> {
        self.wav.seek(start as u32)?;
        Ok(self.wav.samples::<i16>())
    }

    pub fn read(
        &mut self,
        start: usize,
        len: usize,
        data: &mut [Vec<f32>; 2],
    ) -> hound::Result<()> {
        self.wav.seek(start as u32)?;
        for channel in data.iter_mut() {
            channel.clear();
        }
        let mut samples = self.wav.samples::<i16>();
        for _ in 0..len {
            for channel in &mut data[..self.channels] {
                let sample = samples
                    .next()
                    .ok_or(hound::Error::FormatError("truncated PCM data"))??;
                channel.push(f32::from(sample));
            }
        }
        Ok(())
    }

    pub fn find_marker(&mut self, end: bool, limit: usize) -> hound::Result<Option<Marker>> {
        let frequencies = if end {
            [END_TONES[2], END_TONES[1], END_TONES[0]]
        } else {
            START_TONES
        };
        let coefficients = frequencies.map(|frequency| {
            2.0 * (std::f32::consts::TAU * frequency as f32 / SAMPLE_RATE as f32).cos()
        });
        let mut tracks = [Track::default(), Track::default()];
        let mut data = [Vec::new(), Vec::new()];
        let mut best: Option<Marker> = None;
        let mut found_at = 0;
        let windows = if end {
            self.len.saturating_sub(limit)
        } else {
            limit
        } / WINDOW;
        // Batch reads keep the backwards scan sequential within each second of audio.
        for first in (0..windows).step_by(50) {
            let count = (windows - first).min(50);
            let offset = if end {
                self.len - (first + count) * WINDOW
            } else {
                first * WINDOW
            };
            self.read(offset, count * WINDOW, &mut data)?;

            for index in 0..count {
                let block = if end { count - index - 1 } else { index };
                let samples = block * WINDOW..(block + 1) * WINDOW;
                let edge = offset + if end { samples.end } else { samples.start };
                for (channel, track) in tracks[..self.channels].iter_mut().enumerate() {
                    if let Some((edge, score)) = track.update(
                        classify(&data[channel][samples.clone()], coefficients),
                        edge,
                    ) {
                        if best.is_none() {
                            found_at = first + index;
                        }
                        if best.is_none_or(|previous| previous.score < score) {
                            best = Some(Marker {
                                edge,
                                channel,
                                score,
                            });
                        }
                    }
                }
                if best.is_some() && first + index >= found_at + 3 {
                    return Ok(best);
                }
            }
        }
        Ok(best)
    }
}

fn classify(samples: &[f32], coefficients: [f32; 3]) -> Option<(usize, f32)> {
    let energy = samples.iter().map(|sample| sample * sample).sum::<f32>();
    if energy < WINDOW as f32 * 16.0 {
        return None;
    }
    let mean = samples.iter().sum::<f32>() / WINDOW as f32;
    let energy = energy - WINDOW as f32 * mean * mean;
    if energy < WINDOW as f32 * 16.0 {
        return None;
    }
    for (index, coefficient) in coefficients.into_iter().enumerate() {
        // These marker tones each complete an integer number of cycles in a window.
        let (mut previous, mut before_previous) = (0.0, 0.0);
        for &sample in samples {
            (previous, before_previous) =
                (sample + coefficient * previous - before_previous, previous);
        }
        let ratio = 2.0
            * (previous * previous + before_previous * before_previous
                - coefficient * previous * before_previous)
            / (WINDOW as f32 * energy);
        if ratio >= 0.63 {
            return Some((index, ratio.min(1.0) * energy));
        }
    }
    None
}

#[derive(Default)]
struct Track {
    edge: usize,
    tone: usize,
    count: usize,
    gap: usize,
    score: f32,
}

impl Track {
    fn update(&mut self, hit: Option<(usize, f32)>, edge: usize) -> Option<(usize, f32)> {
        let Some((tone, score)) = hit else {
            self.gap += 1;
            if self.gap > 2 {
                *self = Self::default();
            }
            return None;
        };
        if self.count > 0 && tone == self.tone {
            self.count += 1;
            self.score += score;
        } else if tone == self.tone + 1 && (45..=55).contains(&self.count) {
            self.tone = tone;
            self.count = 1;
            self.score += score;
        } else {
            *self = Self::default();
            if tone == 0 {
                self.edge = edge;
                self.count = 1;
                self.score = score;
            }
        }
        self.gap = 0;
        (self.tone == 2 && self.count == 45).then_some((self.edge, self.score))
    }
}
