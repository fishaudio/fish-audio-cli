// File and pipe output for non-MP3 synthesis. WAV lengths are only known at EOF.
use super::{audio::Interrupt, options::Format};
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex},
};

pub(super) struct Encoded {
    pub format: Format,
    pub rate: u32,
    player: Option<(Arc<Mutex<Child>>, Option<ChildStdin>)>,
}
impl Encoded {
    pub fn open(
        format: Format,
        rate: Option<u32>,
        play: bool,
        interrupt: &Interrupt,
    ) -> Result<Self> {
        let rate = rate.unwrap_or(if format == Format::Opus { 48000 } else { 44100 });
        let player = if play {
            let mut cmd = Command::new("ffplay");
            cmd.args(["-nodisp", "-autoexit", "-loglevel", "error"]);
            if format == Format::Pcm {
                cmd.args([
                    "-f",
                    "s16le",
                    "-ar",
                    &rate.to_string(),
                    "-ch_layout",
                    "mono",
                ]);
            }
            let mut child = cmd
                .args(["-i", "pipe:0"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .context("Install ffplay for Opus/non-native playback, or save with -o FILE.")?;
            let stdin = child.stdin.take();
            let child = Arc::new(Mutex::new(child));
            interrupt.track_player(&child);
            Some((child, stdin))
        } else {
            None
        };
        Ok(Self {
            format,
            rate,
            player,
        })
    }
    pub fn play(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some((_, stdin)) = &mut self.player {
            stdin
                .as_mut()
                .context("Playback pipe closed")?
                .write_all(bytes)?;
        }
        Ok(())
    }
    pub fn finish(&mut self) -> Result<()> {
        if let Some((child, mut stdin)) = self.player.take() {
            drop(stdin.take());
            ensure!(
                child.lock().unwrap().wait()?.success(),
                "Audio playback failed"
            );
        }
        Ok(())
    }
    pub fn validate(&self, file: &mut File) -> Result<f64> {
        match self.format {
            Format::Wav => {
                crate::media::finish_infill_wav(file)?;
                file.rewind()?;
                let mut header = [0u8; 12];
                file.read_exact(&mut header)?;
                let mut byte_rate = 0;
                let mut data = 0;
                while file.stream_position()? < file.metadata()?.len() {
                    let mut chunk = [0; 8];
                    file.read_exact(&mut chunk)?;
                    let size = u32::from_le_bytes(chunk[4..].try_into()?);
                    let next = file.stream_position()? + u64::from(size) + u64::from(size % 2);
                    if &chunk[..4] == b"fmt " {
                        let mut fmt = [0u8; 16];
                        file.read_exact(&mut fmt)?;
                        byte_rate = u32::from_le_bytes(fmt[8..12].try_into()?);
                    } else if &chunk[..4] == b"data" {
                        data = size;
                    }
                    file.seek(SeekFrom::Start(next))?;
                }
                ensure!(byte_rate > 0 && data > 0, "Empty WAV audio");
                Ok(f64::from(data) / f64::from(byte_rate))
            }
            Format::Pcm => {
                let len = file.metadata()?.len();
                ensure!(
                    len > 0 && len.is_multiple_of(2),
                    "Incomplete 16-bit PCM audio"
                );
                Ok(len as f64 / (2. * f64::from(self.rate)))
            }
            Format::Opus => opus_duration(file),
            Format::Mp3 => unreachable!(),
        }
    }
}
impl Drop for Encoded {
    fn drop(&mut self) {
        if let Some((child, mut stdin)) = self.player.take() {
            drop(stdin.take());
            let mut child = child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
pub(crate) fn opus_duration(file: &mut File) -> Result<f64> {
    file.rewind()?;
    let len = file.metadata()?.len();
    let mut end = None;
    let mut preskip = 0;
    let mut first = true;
    while file.stream_position()? < len {
        let mut header = [0u8; 27];
        file.read_exact(&mut header)?;
        ensure!(
            &header[..4] == b"OggS" && header[4] == 0,
            "Invalid Ogg Opus page"
        );
        let mut sizes = vec![0u8; header[26] as usize];
        file.read_exact(&mut sizes)?;
        let size: u64 = sizes.iter().map(|&v| u64::from(v)).sum();
        let next = file.stream_position()? + size;
        ensure!(
            next <= len && end.is_none(),
            "Truncated or unexpected Opus page"
        );
        if first {
            let mut ident = [0u8; 19];
            ensure!(size >= 19, "Missing Opus header");
            file.read_exact(&mut ident)?;
            ensure!(&ident[..8] == b"OpusHead", "Expected Opus audio");
            preskip = u64::from(u16::from_le_bytes(ident[10..12].try_into()?));
            first = false;
        }
        if header[5] & 4 != 0 {
            end = Some(u64::from_le_bytes(header[6..14].try_into()?));
        }
        file.seek(SeekFrom::Start(next))?;
    }
    let samples = end
        .context("Opus stream has no final page")?
        .checked_sub(preskip)
        .context("Invalid final Opus position")?;
    ensure!(samples > 0, "Empty Opus audio");
    Ok(samples as f64 / 48000.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_partial_encoded_outputs() {
        for (format, bytes) in [
            (Format::Pcm, &b"x"[..]),
            (Format::Opus, b"OggS"),
            (Format::Wav, b"RIFF"),
        ] {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(bytes).unwrap();
            let sink = Encoded::open(format, Some(16000), false, &Interrupt::default()).unwrap();
            assert!(sink.validate(&mut file).is_err());
        }
    }
}
