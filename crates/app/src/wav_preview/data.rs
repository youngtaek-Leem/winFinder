use hound::{Sample, SampleFormat};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const MAX_COLUMNS: usize = 2048;
const MAX_PEAKS: usize = 262_144;

#[derive(Clone, Copy, Debug)]
pub(super) struct Info {
    pub channels: usize,
    pub sample_rate: u32,
    pub frames: u32,
}

impl Info {
    pub fn duration(self) -> f64 {
        f64::from(self.frames) / f64::from(self.sample_rate)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    first: u64,
    end: u64,
    columns: usize,
}

impl Range {
    pub fn new(info: Info, start: f64, span: f64, pixels: usize) -> Self {
        let rate = f64::from(info.sample_rate);
        let frame_limit = u64::from(info.frames);
        let first = ((start * rate).floor() as u64).min(frame_limit - 1);
        // Limit the bucket computation to audio frames. The renderer keeps the
        // requested time axis, including any space beyond the end of the file.
        let end = ((start + span) * rate).ceil() as u64;
        let end = end.clamp(first + 1, frame_limit);
        let columns = pixels
            .clamp(1, MAX_COLUMNS)
            .min(MAX_PEAKS / info.channels)
            .min((end - first) as usize);
        Self {
            first,
            end,
            columns,
        }
    }

    fn boundary(self, column: usize) -> u64 {
        self.first + (self.end - self.first) * column as u64 / self.columns as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Peak {
    pub min: f32,
    pub max: f32,
}

impl Default for Peak {
    fn default() -> Self {
        Self {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
        }
    }
}

pub(super) struct Envelope {
    pub seconds: Vec<f64>,
    pub peaks: Vec<Peak>,
    pub individual_samples: bool,
}

pub(super) struct WaveFile {
    pub info: Info,
    input: BufReader<File>,
    data_start: u64,
    bytes_per_sample: u16,
    sample_format: SampleFormat,
}

impl WaveFile {
    pub fn open(path: &Path) -> Result<Self, hound::Error> {
        let mut input = BufReader::with_capacity(64 * 1024, File::open(path)?);
        let reader = hound::WavReader::new(&mut input)?;
        let spec = reader.spec();
        let frames = reader.duration();
        let samples = reader.len();
        if spec.sample_rate == 0 || frames == 0 {
            return Err(hound::Error::FormatError(
                "WAV has no audio frames or sample rate",
            ));
        }

        // Hound's seek uses valid bits as the storage width. Read the data
        // length to seek correctly when valid bits take up a wider container.
        let data_start = input.stream_position()?;
        input.seek(SeekFrom::Start(data_start - 4))?;
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let data_size = u32::from_le_bytes(size);
        let bytes_per_sample = data_size / samples;
        match (spec.sample_format, bytes_per_sample) {
            (SampleFormat::Int, 1..=4) | (SampleFormat::Float, 4) => {}
            _ => return Err(hound::Error::Unsupported),
        }
        if data_size % samples != 0
            || data_start + u64::from(data_size) > input.get_ref().metadata()?.len()
        {
            return Err(hound::Error::FormatError("WAV data chunk is truncated"));
        }

        Ok(Self {
            info: Info {
                channels: usize::from(spec.channels),
                sample_rate: spec.sample_rate,
                frames,
            },
            input,
            data_start,
            bytes_per_sample: bytes_per_sample as u16,
            sample_format: spec.sample_format,
        })
    }

    pub fn envelope(
        &mut self,
        range: Range,
        current: impl Fn() -> bool,
    ) -> Result<Option<Envelope>, hound::Error> {
        let channels = self.info.channels;
        let position =
            self.data_start + range.first * channels as u64 * u64::from(self.bytes_per_sample);
        self.input.seek(SeekFrom::Start(position))?;
        let bits = self.bytes_per_sample * 8;
        let normalization = 2_f32.powi(1 - i32::from(bits));
        let check_interval = (8192 / channels).max(1) as u64;
        let mut result = Envelope {
            seconds: Vec::with_capacity(range.columns),
            peaks: Vec::with_capacity(range.columns * channels),
            individual_samples: range.end - range.first == range.columns as u64,
        };
        let mut first = range.first;
        for column in 0..range.columns {
            if !current() {
                return Ok(None);
            }
            let last = range.boundary(column + 1);
            let offset = result.peaks.len();
            result.peaks.resize(offset + channels, Peak::default());
            for frame in first..last {
                if frame % check_interval == 0 && !current() {
                    return Ok(None);
                }
                for peak in &mut result.peaks[offset..] {
                    let value = match self.sample_format {
                        SampleFormat::Int => {
                            i32::read(
                                &mut self.input,
                                SampleFormat::Int,
                                self.bytes_per_sample,
                                bits,
                            )? as f32
                                * normalization
                        }
                        SampleFormat::Float => f32::read(
                            &mut self.input,
                            SampleFormat::Float,
                            self.bytes_per_sample,
                            bits,
                        )?,
                    };
                    if value.is_finite() {
                        peak.min = peak.min.min(value);
                        peak.max = peak.max.max(value);
                    }
                }
            }
            let middle = first as f64 + (last - first - 1) as f64 * 0.5;
            result
                .seconds
                .push(middle / f64::from(self.info.sample_rate));
            first = last;
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hound::{WavSpec, WavWriter};

    #[test]
    fn reads_independent_stereo_peaks_and_seeks_in_sample_frames() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("impulses.wav");
        let mut writer = WavWriter::create(
            &path,
            WavSpec {
                channels: 2,
                sample_rate: 8,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        for frame in 0..8 {
            writer
                .write_sample(if frame == 1 { -16384_i16 } else { 0 })
                .unwrap();
            writer
                .write_sample(if frame == 6 { 24576_i16 } else { 0 })
                .unwrap();
        }
        writer.finalize().unwrap();

        let mut wave = WaveFile::open(&path).unwrap();
        assert_eq!(wave.info.duration(), 1.0);
        let full = Range::new(wave.info, 0.0, 1.0, 2);
        let envelope = wave.envelope(full, || true).unwrap().unwrap();
        assert_eq!(envelope.seconds, [0.1875, 0.6875]);
        assert_eq!(
            envelope.peaks,
            [
                Peak {
                    min: -0.5,
                    max: 0.0
                },
                Peak { min: 0.0, max: 0.0 },
                Peak { min: 0.0, max: 0.0 },
                Peak {
                    min: 0.0,
                    max: 0.75
                },
            ]
        );

        let visible = Range::new(wave.info, 0.75, 0.25, 50);
        let envelope = wave.envelope(visible, || true).unwrap().unwrap();
        assert_eq!(envelope.seconds, [0.75, 0.875]);
        assert!(envelope.individual_samples);
        assert_eq!(
            envelope.peaks[1],
            Peak {
                min: 0.75,
                max: 0.75
            }
        );
        assert!(wave.envelope(full, || false).unwrap().is_none());
    }

    #[test]
    fn float_wave_keeps_values_and_leaves_the_axis_blank_after_eof() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("float.wav");
        let mut writer = WavWriter::create(
            &path,
            WavSpec {
                channels: 1,
                sample_rate: 4,
                bits_per_sample: 32,
                sample_format: SampleFormat::Float,
            },
        )
        .unwrap();
        for sample in [0.125_f32, -1.5, f32::NAN, 0.25] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();

        let mut wave = WaveFile::open(&path).unwrap();
        let range = Range::new(wave.info, 0.0, 2.0, 8);
        let envelope = wave.envelope(range, || true).unwrap().unwrap();
        assert_eq!(envelope.seconds, [0.0, 0.25, 0.5, 0.75]);
        assert_eq!(
            envelope.peaks[1],
            Peak {
                min: -1.5,
                max: -1.5
            }
        );
        assert_eq!(envelope.peaks[2], Peak::default());
        drop(wave);

        let length = std::fs::metadata(&path).unwrap().len();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(length - 1)
            .unwrap();
        assert!(WaveFile::open(&path).is_err());
    }
}
