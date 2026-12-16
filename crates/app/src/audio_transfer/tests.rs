use super::*;
use std::io::Cursor;
use tempfile::tempdir;

fn pseudo_random(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

fn test_bytes(len: usize) -> Vec<u8> {
    let mut random = 0x159d_bf71;
    (0..len).map(|_| pseudo_random(&mut random) as u8).collect()
}

fn setup(folder: &Path, name: &str, data: &[u8]) -> (PathBuf, PathBuf, PathBuf) {
    let source = folder.join(name);
    let key = folder.join("비밀.wfkey.txt");
    fs::write(&source, data).unwrap();
    let expected = estimate(&source).unwrap();
    let wav = encrypt(&source, &key, |_| {}).unwrap();
    assert_eq!(fs::metadata(&wav).unwrap().len(), expected.wav_bytes);
    let key_bytes = read_key(&key).unwrap();
    assert!(key_bytes.legacy_header.is_none());
    let expected = key_bytes
        .secret
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(fs::read_to_string(&key).unwrap(), format!("{expected}\n"));
    (source, key, wav)
}

fn setup_legacy(folder: &Path, name: &str, data: &[u8]) -> (PathBuf, PathBuf, PathBuf) {
    let source = folder.join(name);
    fs::write(&source, data).unwrap();
    let id = [65; 8];
    let key = [29; KEY_SIZE];
    let envelope = seal(&source, id, &[52; 12], &key).unwrap();
    let key_path = folder.join("legacy.wfkey");
    fs::write(
        &key_path,
        [KEY_MAGIC.as_slice(), &[VERSION], &id, &key].concat(),
    )
    .unwrap();
    let wav = folder.join("legacy.wav");
    let mut file = File::create(&wav).unwrap();
    encode_legacy_wav(&mut file, id, &envelope, &mut |_| {}).unwrap();
    (source, key_path, wav)
}

fn samples(path: &Path) -> Vec<i16> {
    hound::WavReader::open(path)
        .unwrap()
        .samples()
        .map(Result::unwrap)
        .collect()
}

fn write_capture(path: &Path, data: &[i16], sample_rate: u32, channels: u16) {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut output = hound::WavWriter::create(path, spec).unwrap();
    wave::write_samples(&mut output, data).unwrap();
    output.finalize().unwrap();
}

#[test]
fn audio_transfer_empty_file_korean_name_and_collision_round_trip() {
    let folder = tempdir().unwrap();
    let name = "한글 기록.v1.txt";
    let (source, key, wav) = setup(folder.path(), name, b"");
    let restored = decrypt(&wav, &key, folder.path(), |_| {}).unwrap();
    assert_eq!(restored.file_name().unwrap(), "한글 기록.v1 (1).txt");
    assert_eq!(fs::read(&restored).unwrap(), b"");
    assert_eq!(fs::read(source).unwrap(), b"");

    let mut reader = hound::WavReader::open(wav).unwrap();
    assert_eq!(reader.spec().channels, pcm::CHANNELS);
    let envelope_size = HEADER_SIZE + 2 + 2 * name.encode_utf16().count() + TAG_SIZE;
    assert_eq!(reader.duration() as usize, pcm::frame_count(envelope_size));
    let mut data = reader.samples::<i16>();
    assert_eq!(data.next().unwrap().unwrap(), 0);
    assert!(
        data.take(SAMPLE_RATE as usize - 1)
            .any(|sample| sample.unwrap() != 0)
    );
}

#[test]
fn audio_transfer_legacy_payload_with_padding_noise_gain_stereo_and_clock_drift() {
    let folder = tempdir().unwrap();
    let data = test_bytes(33_629);
    let (source, key, wav) = setup_legacy(folder.path(), "복원 대상.bin", &data);
    let signal = samples(&wav);

    // A second channel carries unrelated noise. The data channel has clipping
    // headroom, an inverted gain, noise, one-sample echoes, and 200 ppm clock drift.
    let capture = folder.path().join("capture.wav");
    let mut writer = hound::WavWriter::create(
        &capture,
        hound::WavSpec {
            channels: 2,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    let pad_before = 27_348;
    let pad_after = 13_723;
    let scale = 1.0002;
    let mut random = 0x8493_623b;
    let mut previous = 0.0;
    for index in 0..pad_before + (signal.len() as f64 * scale) as usize + pad_after {
        let offset = (index as f64 - pad_before as f64) / scale;
        let sample = if offset >= 0.0 && offset < (signal.len() - 1) as f64 {
            let base = offset as usize;
            let frac = offset.fract();
            f64::from(signal[base]) * (1.0 - frac) + f64::from(signal[base + 1]) * frac
        } else {
            0.0
        };
        let noise = i32::from(pseudo_random(&mut random) as i16);
        writer.write_sample((noise / 5) as i16).unwrap();
        writer
            .write_sample(
                (-0.45 * sample - 0.085 * previous + f64::from(noise) * 0.003 + 150.0) as i16,
            )
            .unwrap();
        previous = sample;
    }
    writer.finalize().unwrap();

    fs::remove_file(&source).unwrap();
    let restored = decrypt(&capture, &key, folder.path(), |_| {}).unwrap();
    assert_eq!(source, restored);
    assert_eq!(fs::read(restored).unwrap(), data);
}

#[test]
fn audio_transfer_legacy_recovers_four_erased_frames_and_rejects_five() {
    let folder = tempdir().unwrap();
    let data = test_bytes(25_000);
    let (source, key, wav) = setup_legacy(folder.path(), "손실.bin", &data);
    let mut signal = samples(&wav);
    let capture = folder.path().join("dropout.wav");
    let destination = folder.path().join("restored");
    fs::create_dir(&destination).unwrap();

    signal[MARKER_SAMPLES..MARKER_SAMPLES + 4 * FRAME_SAMPLES].fill(0);
    write_capture(&capture, &signal, SAMPLE_RATE, 1);
    let restored = decrypt(&capture, &key, &destination, |_| {}).unwrap();
    assert_eq!(restored.file_name(), source.file_name());
    assert_eq!(fs::read(&restored).unwrap(), data);
    fs::remove_file(restored).unwrap();

    signal[MARKER_SAMPLES + 4 * FRAME_SAMPLES..MARKER_SAMPLES + 5 * FRAME_SAMPLES].fill(0);
    write_capture(&capture, &signal, SAMPLE_RATE, 1);
    assert_eq!(
        decrypt(&capture, &key, &destination, |_| {}).unwrap_err(),
        MISSING_DATA
    );
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
}

#[test]
fn audio_transfer_legacy_reacquires_timing_after_recording_discontinuities() {
    let folder = tempdir().unwrap();
    let data = test_bytes(38_000);
    let (source, key, wav) = setup_legacy(folder.path(), "resync.bin", &data);
    let mut signal = samples(&wav);
    // An interruption inserts silence inside one frame and shifts every
    // following sample out of the nominal frame positions.
    let pause = MARKER_SAMPLES + FRAME_SAMPLES * 8 + FRAME_SAMPLES / 2;
    signal.splice(pause..pause, std::iter::repeat_n(0, 6144));
    let cut = MARKER_SAMPLES + FRAME_SAMPLES * 25 + FRAME_SAMPLES / 2;
    signal.drain(cut..cut + 1300);
    let capture = folder.path().join("interrupted.wav");
    write_capture(&capture, &signal, SAMPLE_RATE, 1);

    fs::remove_file(&source).unwrap();
    let restored = decrypt(&capture, &key, folder.path(), |_| {}).unwrap();
    assert_eq!(source, restored);
    assert_eq!(fs::read(restored).unwrap(), data);
}

#[test]
fn audio_transfer_spdif_recovers_corrupt_stereo_frames_with_leading_and_trailing_audio() {
    let folder = tempdir().unwrap();
    let data = test_bytes(1024 * 1024);
    let (source, key, wav) = setup(folder.path(), "digital.bin", &data);
    assert_eq!(fs::metadata(&wav).unwrap().len(), 2_209_016);
    let reader = hound::WavReader::open(&wav).unwrap();
    assert_eq!(reader.spec().sample_rate, SAMPLE_RATE);
    assert_eq!(reader.spec().bits_per_sample, 16);
    assert_eq!(reader.spec().channels, 2);

    let mut signal = vec![0; 373 * 2];
    signal.extend(samples(&wav));
    signal.extend([0; 999 * 2]);
    let sync = 373 + MARKER_SAMPLES;
    let first_block = sync + pcm::PREFIX_FRAMES;
    let second_block = first_block + pcm::BLOCK_DATA / pcm::BYTES_PER_FRAME + 2;
    for frame in [sync, sync + 4, first_block + 80, second_block + 50] {
        for sample in &mut signal[frame * 2..frame * 2 + 2] {
            *sample ^= 0x5a9b;
        }
    }

    let capture = folder.path().join("spdif-capture.wav");
    write_capture(&capture, &signal, SAMPLE_RATE, 2);
    fs::remove_file(&source).unwrap();
    let restored = decrypt(&capture, &key, folder.path(), |_| {}).unwrap();
    assert_eq!(source, restored);
    assert_eq!(fs::read(&restored).unwrap(), data);
}

#[test]
fn audio_transfer_spdif_rejects_errors_beyond_parity_and_gain_changes() {
    let folder = tempdir().unwrap();
    let (_, key, wav) = setup(folder.path(), "damaged.bin", &test_bytes(2500));
    let mut signal = samples(&wav);
    let capture = folder.path().join("damaged.wav");
    let destination = folder.path().join("destination");
    fs::create_dir(&destination).unwrap();
    let first_block = MARKER_SAMPLES + pcm::PREFIX_FRAMES;
    for sample in &mut signal[(first_block + 40) * 2..(first_block + 42) * 2] {
        *sample ^= 0x5a9b;
    }
    write_capture(&capture, &signal, SAMPLE_RATE, 2);
    assert!(decrypt(&capture, &key, &destination, |_| {}).is_err());

    let signal: Vec<_> = samples(&wav).into_iter().map(|sample| sample / 2).collect();
    write_capture(&capture, &signal, SAMPLE_RATE, 2);
    let error = decrypt(&capture, &key, &destination, |_| {}).unwrap_err();
    assert!(error.contains("S/PDIF PCM 데이터 시작"), "{error}");
    assert_eq!(fs::read_dir(destination).unwrap().count(), 0);
}

#[test]
fn audio_transfer_rejects_wrong_key_tampered_envelope_and_missing_markers() {
    let folder = tempdir().unwrap();
    let (source, key, wav) = setup(folder.path(), "checked.txt", b"data");
    let (_, wrong_key, _) = {
        let other = folder.path().join("other");
        fs::create_dir(&other).unwrap();
        setup(&other, "other.bin", b"other")
    };
    let output = folder.path().join("output");
    fs::create_dir(&output).unwrap();
    assert!(
        decrypt(&wav, &wrong_key, &output, |_| {})
            .unwrap_err()
            .contains("인증")
    );
    let correct = read_key(&key).unwrap();
    let id = [73; 8];
    let mut data = seal(&source, id, &[101_u8; 12], &correct.secret[..]).unwrap();
    data[HEADER_SIZE + 5] ^= 1;
    assert!(
        open_envelope(&mut data, None, &correct.secret[..])
            .unwrap_err()
            .contains("인증")
    );

    let capture = folder.path().join("trimmed.wav");
    let signal = samples(&wav);
    write_capture(
        &capture,
        &signal[..signal.len() - MARKER_SAMPLES * 2],
        SAMPLE_RATE,
        2,
    );
    assert!(
        decrypt(&capture, &key, &output, |_| {})
            .unwrap_err()
            .contains("종료 신호")
    );
    write_capture(&capture, &signal[MARKER_SAMPLES * 2..], SAMPLE_RATE, 2);
    assert!(
        decrypt(&capture, &key, &output, |_| {})
            .unwrap_err()
            .contains("시작 신호")
    );
    write_capture(&capture, &[0; 4], 44_100, 2);
    assert!(
        decrypt(&capture, &key, &output, |_| {})
            .unwrap_err()
            .contains("48 kHz")
    );
    assert_eq!(fs::read_dir(output).unwrap().count(), 0);
}

#[test]
fn audio_transfer_parses_text_keys_and_restores_legacy_binary_pcm_keys() {
    let folder = tempdir().unwrap();
    let text_key = folder.path().join("text.txt");
    fs::write(
        &text_key,
        "\u{feff}00 11 22 33 44 55 66 77\r\n88 99 aa bb cc dd ee ff\n",
    )
    .unwrap();
    let parsed = read_key(&text_key).unwrap();
    let secret = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    assert_eq!(*parsed.secret, secret);
    assert!(parsed.legacy_header.is_none());

    for invalid in [
        "a b",
        "000102030405060708090a0b0c0d0e0f",
        "aa aa aa aa AA aa aa aa aa aa aa aa aa aa aa zz",
    ] {
        fs::write(&text_key, invalid).unwrap();
        assert_eq!(read_key(&text_key).err().as_deref(), Some(INVALID_KEY));
    }

    let source = folder.path().join("파일.bin");
    fs::write(&source, b"legacy PCM").unwrap();
    let id = [42; 8];
    let binary_key = folder.path().join("legacy.wfkey");
    fs::write(
        &binary_key,
        [KEY_MAGIC.as_slice(), &[PCM_KEY_VERSION], &id, &secret].concat(),
    )
    .unwrap();
    let envelope = seal(&source, id, &[7; 12], &secret).unwrap();
    let wav = folder.path().join("legacy.wav");
    pcm::encode(&mut File::create(&wav).unwrap(), &envelope, &mut |_| {}).unwrap();
    let output = tempdir().unwrap();
    let restored = decrypt(&wav, &binary_key, output.path(), |_| {}).unwrap();
    assert_eq!(restored.file_name(), source.file_name());
    assert_eq!(fs::read(restored).unwrap(), b"legacy PCM");
}

#[test]
fn audio_transfer_declines_an_existing_key_file_and_unsafe_names() {
    let folder = tempdir().unwrap();
    let source = folder.path().join("source.bin");
    let key = folder.path().join("existing.wfkey");
    fs::write(&source, b"source").unwrap();
    fs::write(&key, b"existing").unwrap();
    assert!(encrypt(&source, &key, |_| {}).is_err());
    assert_eq!(fs::read(&key).unwrap(), b"existing");
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    assert!(estimate(folder.path()).is_err());
    File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_len(MAX_BYTES as u64 + 1)
        .unwrap();
    assert!(estimate(&source).unwrap_err().contains("10 MiB"));
    for name in [
        "..",
        "a/b",
        "a\\b",
        "C:\\foo",
        "a:stream",
        "CON.txt",
        "LPT².txt",
        "NUL ",
        "a.",
    ] {
        assert!(
            validate_name(&name.encode_utf16().collect::<Vec<_>>()).is_err(),
            "{name}"
        );
    }
    let long = OsString::from(format!("{}x.{}", "길".repeat(250), "txt"));
    let collision = numbered_name(&long, 999);
    let units = name_units(&collision);
    assert!(units.len() <= MAX_NAME_UNITS);
    assert!(validate_name(&units).is_ok());
}

#[test]
fn audio_transfer_marker_duration_and_order() {
    let mut bytes = Cursor::new(Vec::new());
    let mut writer = wave::writer(&mut bytes, 2).unwrap();
    wave::write_marker(&mut writer, false).unwrap();
    wave::write_marker(&mut writer, true).unwrap();
    writer.finalize().unwrap();
    let mut reader = hound::WavReader::new(Cursor::new(bytes.into_inner())).unwrap();
    let mut samples = reader.samples::<i16>();
    for frequency in [950, 1450, 2050, 1100, 1650, 2300] {
        let part: Vec<_> = samples
            .by_ref()
            .take(SAMPLE_RATE as usize * 2)
            .step_by(2)
            .map(|sample| f64::from(sample.unwrap()))
            .collect();
        assert_eq!(part.len(), SAMPLE_RATE as usize);
        let correlation: f64 = part
            .iter()
            .enumerate()
            .map(|(index, value)| {
                value
                    * (std::f64::consts::TAU * f64::from(frequency) * index as f64
                        / f64::from(SAMPLE_RATE))
                    .sin()
            })
            .sum();
        assert!(correlation > 350_000_000.0);
    }
    assert!(samples.next().is_none());
}

#[test]

fn audio_transfer_maximum_size_round_trip() {
    let folder = tempdir().unwrap();
    let source_contents = test_bytes(MAX_BYTES);
    let (source, key, wav) = setup(folder.path(), "최대 파일.bin", &source_contents);
    assert_eq!(fs::metadata(wav.as_path()).unwrap().len(), 11_720_796);
    fs::remove_file(&source).unwrap();
    let restored = decrypt(&wav, &key, folder.path(), |_| {}).unwrap();
    assert_eq!(source, restored);
    assert_eq!(fs::read(&restored).unwrap(), source_contents);
}
