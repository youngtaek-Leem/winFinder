use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

pub struct AudioPlayer {
    player: Player,
    _stream: MixerDeviceSink,
}

impl AudioPlayer {
    pub fn open(path: &Path, start_paused: bool) -> Result<Self, String> {
        let stream = DeviceSinkBuilder::open_default_sink().map_err(|err| err.to_string())?;
        let player = Player::connect_new(stream.mixer());
        queue_file(&player, path, start_paused)?;
        Ok(Self {
            player,
            _stream: stream,
        })
    }

    pub fn toggle(&self) {
        if self.player.is_paused() {
            self.player.play();
        } else {
            self.player.pause();
        }
    }

    pub fn stop(&self) {
        self.player.stop();
    }

    pub fn is_paused(&self) -> bool {
        self.player.is_paused()
    }
}

fn queue_file(player: &Player, path: &Path, start_paused: bool) -> Result<(), String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    let decoder =
        Decoder::new(BufReader::new(file)).map_err(|err| format!("오디오 디코딩 실패: {err}"))?;
    if start_paused {
        player.pause();
    }
    player.append(decoder);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queues_wav_paused_until_the_user_starts_playback() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("playback.wav");
        let mut writer = hound::WavWriter::create(
            &path,
            hound::WavSpec {
                channels: 1,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(1000_i16).unwrap();
        writer.finalize().unwrap();
        let (player, _output) = Player::new();
        queue_file(&player, &path, true).unwrap();
        assert!(!player.empty());
        assert!(player.is_paused());
        player.play();
        assert!(!player.is_paused());
    }
}
