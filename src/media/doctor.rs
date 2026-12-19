use super::{player, validate_output};
use crate::{Output, failure};
use anyhow::{Context, Result};
use clap::Subcommand;
use serde_json::json;
use std::{io::Write, path::PathBuf};

#[derive(Subcommand)]
pub(crate) enum Doctor {
    /// Check local decoding, player and audio output without a network request
    #[command(after_help = "Examples:
  fa doctor audio                Check the local setup silently
  fa doctor audio --play         Play a short test chime
  fa doctor audio demo.wav       Check a file without playing it
  fa doctor audio --json         Inspect the results in a script

No account or API credit is needed. Only --play sends sound to your output.
A successful player exit cannot check your speaker volume or mute switch.")]
    Audio {
        /// Decode this recording instead of the built-in test chime
        file: Option<PathBuf>,
        /// Play the chime or supplied recording through the local file player
        #[arg(long)]
        play: bool,
    },
}

impl Doctor {
    pub(crate) fn execute(self) -> Result<Output> {
        let Self::Audio { file, play } = self;
        let sample;
        let (path, label) = match &file {
            Some(path) => {
                if !path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                    return Err(super::invalid(
                        "Choose a nonempty, readable local audio file.",
                    ));
                }
                (path.as_path(), "Local file")
            }
            None => {
                sample = write_chime().context("Cannot prepare the offline test chime.")?;
                (sample.path(), "Test chime")
            }
        };
        let format = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let seconds = validate_output(path, &format).map_err(|_| {
            failure("decode_failed", 2, "The built-in decoder could not read this file. Check the file or try MP3 or PCM WAV.")
        })?;
        let name = player::available()?;
        let device = output_device()?;
        if play {
            super::play_file(path).map_err(|err| {
                if err.is::<crate::Failure>() {
                    return err;
                }
                failure(
                    "playback_failed",
                    1,
                    &format!("Could not play the audio. Check your default output. {err:#}"),
                )
            })?;
        }
        let status = if play {
            "Playback finished. If silent, check mute, volume and the selected device."
        } else if file.is_some() {
            "No sound played. Add --play to listen to this file."
        } else {
            "No sound played. Run 'fa doctor audio --play' to hear the test chime."
        };
        Ok(Output::new(
            json!({"player":name, "device":device, "decoded":true, "played":play,
                "source":if file.is_some() { "file" } else { "chime" },
                "duration_seconds":(seconds * 1_000_000.0).round() / 1_000_000.0}),
            format!(
                "Player   {name}\nOutput   {}\nDecode   {label}  ·  {seconds:.2} s\n{status}",
                device.as_deref().unwrap_or("System default (not queried)")
            ),
        ))
    }
}

#[cfg(any(target_os = "macos", windows))]
fn output_device() -> Result<Option<String>> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| {
            failure(
                "device_unavailable",
                2,
                "No default audio output. Connect a device or choose one in sound settings.",
            )
        })?;
    device.default_output_config().map_err(|_| {
        failure(
            "device_unavailable",
            2,
            "The default audio output is unavailable. Check system sound settings.",
        )
    })?;
    Ok(device.name().ok().map(|s| crate::terminal::one_line(&s)))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn output_device() -> Result<Option<String>> {
    // Linux playback is delegated to an external player. Only --play exercises the device.
    Ok(None)
}

fn write_chime() -> Result<tempfile::NamedTempFile> {
    use std::f32::consts::TAU;
    const RATE: u32 = 44100;
    const LENGTH: u32 = RATE * 9 / 10;
    let data = LENGTH * 2;
    let mut wav = Vec::with_capacity(data as usize + 44);
    wav.extend(b"RIFF");
    wav.extend((36 + data).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(data.to_le_bytes());
    for frame in 0..LENGTH {
        let t = frame as f32 / RATE as f32;
        let note = |start: f32, hz: f32| {
            let age = (t - start).max(0.0);
            let envelope = (age / 0.02).min(1.0) * (-6.0 * age).exp() * ((0.9 - t) / 0.08).min(1.0);
            (TAU * hz * age).sin() * envelope
        };
        let sample = 4600.0 * (note(0.0, 523.25) + note(0.22, 784.0));
        wav.extend((sample as i16).to_le_bytes());
    }
    let mut sample = tempfile::Builder::new().suffix(".wav").tempfile()?;
    sample.write_all(&wav)?;
    sample.flush()?;
    Ok(sample)
}

#[cfg(test)]
#[test]
fn built_in_chime_decodes_and_is_temporary() {
    let file = write_chime().unwrap();
    let path = file.path().to_owned();
    let bytes = std::fs::read(&path).unwrap();
    super::validate_wav(&bytes).unwrap();
    assert!(bytes[44..].iter().any(|&b| b != 0));
    assert!((validate_output(&path, "wav").unwrap() - 0.9).abs() < 0.001);
    drop(file);
    assert!(!path.exists());
}
