use super::mic::Microphone;
use anyhow::{Context, Result, bail, ensure};
use std::{io, path::Path, thread};
use symphonia::core::{
    audio::SampleBuffer,
    codecs::{Decoder, DecoderOptions},
    errors::Error,
    formats::FormatReader,
    io::MediaSourceStream,
    probe::Hint,
};
use tokio::sync::mpsc;

pub(super) type Frames = mpsc::Receiver<Result<Vec<u8>>>;

pub(super) fn check_rate(rate: u32) -> Result<u32> {
    if !matches!(
        rate,
        8000 | 12000 | 16000 | 22050 | 24000 | 32000 | 44100 | 48000
    ) {
        return Err(crate::media::invalid(
            "Unsupported live sample rate. Use a 16 kHz mono WAV or set the input device to 48 kHz.",
        ));
    }
    Ok(rate)
}

struct Recording {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    rate: u32,
}

impl Recording {
    fn open(path: &Path) -> Result<(Self, Vec<u8>)> {
        let (file, _) = crate::media::open_recording(path)?;
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let reader = symphonia::default::get_probe()
            .format(
                &hint,
                MediaSourceStream::new(Box::new(file), Default::default()),
                &Default::default(),
                &Default::default(),
            )?
            .format;
        let track = reader
            .tracks()
            .iter()
            .find(|t| t.codec_params.sample_rate.is_some() || t.codec_params.channels.is_some())
            .context("No audio track.")?;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())?;
        let mut source = Self {
            track_id: track.id,
            reader,
            decoder,
            rate: 0,
        };
        let first = source.next()?.context("Recording has no audio frames.")?;
        Ok((source, first))
    }

    fn next(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = self.decoder.decode(&packet)?;
            if decoded.frames() == 0 {
                continue;
            }
            let spec = *decoded.spec();
            if self.rate == 0 {
                self.rate = check_rate(spec.rate)?;
            }
            ensure!(self.rate == spec.rate, "The recording changes sample rate.");
            let channels = spec.channels.count();
            ensure!(channels > 0, "Missing audio channels.");
            let mut samples = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
            samples.copy_interleaved_ref(decoded);
            return Ok(Some(mono(samples.samples(), channels, |s| *s)));
        }
    }
}

pub(super) fn mono<T>(samples: &[T], channels: usize, convert: impl Fn(&T) -> i16) -> Vec<u8> {
    let mut pcm = Vec::with_capacity(samples.len() / channels * 2);
    for frame in samples.chunks_exact(channels) {
        let sum: i64 = frame.iter().map(|s| i64::from(convert(s))).sum();
        pcm.extend_from_slice(&((sum / channels as i64) as i16).to_le_bytes());
    }
    pcm
}

pub(crate) struct Source {
    pub rate: u32,
    pub frames: Frames,
    pub mic: Option<Microphone>,
}

impl Source {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let Some(path) = path else {
            let (mic, frames, rate) = Microphone::open()?;
            return Ok(Self {
                rate,
                frames,
                mic: Some(mic),
            });
        };
        let (mut recording, first) = Recording::open(path)
            .map_err(|e| crate::media::invalid(&format!("Cannot read recording: {e}")))?;
        let rate = recording.rate;
        let (tx, frames) = mpsc::channel(4);
        thread::spawn(move || {
            let mut packet = Some(first);
            while let Some(bytes) = packet {
                for chunk in bytes.chunks(rate as usize / 25 * 2) {
                    if tx.blocking_send(Ok(chunk.to_vec())).is_err() {
                        return;
                    }
                }
                packet = match recording.next() {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(
                            e.context("Cannot decode the rest of the recording.")
                        ));
                        return;
                    }
                };
            }
        });
        Ok(Self {
            rate,
            frames,
            mic: None,
        })
    }

    pub fn start(&mut self) -> Result<()> {
        if let Some(mic) = &mut self.mic {
            mic.start()?;
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<()> {
        if let Some(mic) = &self.mic {
            mic.check()?;
        }
        self.frames.close();
        self.mic.take();
        Ok(())
    }

    pub async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        let frame = self.frames.recv().await.transpose()?;
        if let Some(mic) = &self.mic {
            mic.check()?;
            if frame.is_none() {
                bail!("Microphone disconnected.");
            }
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmixes_stereo_to_signed_little_endian_pcm() {
        let result = mono(&[32000, -32000, -20000, -10000, 32767, 32767], 2, |s| *s);
        assert_eq!(result, [0, 0, 0x68, 0xc5, 0xff, 0x7f]);
    }
}
