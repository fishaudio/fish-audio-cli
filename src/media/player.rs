// One owned playback at a time. Dropping the handle stops and reaps it before a switch.
use super::Interrupt;
use anyhow::{Context, Result};
use std::path::Path;

#[cfg(not(windows))]
mod platform {
    use super::*;
    use std::{
        io::{self, Read},
        process::{Child, Command, Stdio},
        sync::{Arc, Mutex},
        thread,
    };

    #[cfg(target_os = "macos")]
    const PLAYERS: &[&str] = &["afplay"];
    #[cfg(not(target_os = "macos"))]
    const PLAYERS: &[&str] = &["ffplay", "mpv"];

    pub(crate) fn available() -> Result<&'static str> {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::var_os("PATH").unwrap_or_default();
        PLAYERS
            .iter()
            .copied()
            .find(|name| {
                std::env::split_paths(&path).any(|dir| {
                    dir.join(name)
                        .metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                })
            })
            .ok_or_else(|| {
                crate::failure(
                    "player_unavailable",
                    2,
                    &format!(
                        "No local audio player found. Check {} on PATH.",
                        PLAYERS.join(" or ")
                    ),
                )
            })
    }

    pub(crate) struct Player {
        child: Arc<Mutex<Child>>,
        errors: Option<thread::JoinHandle<io::Result<Vec<u8>>>>,
    }

    impl Player {
        pub(crate) fn start(path: &Path, interrupt: Option<&Interrupt>) -> Result<Self> {
            let program = available()?;
            let mut cmd = Command::new(program);
            match program {
                "ffplay" => {
                    cmd.args([
                        "-v",
                        "error",
                        "-nodisp",
                        "-autoexit",
                        "-protocol_whitelist",
                        "file",
                        "-i",
                    ]);
                }
                "mpv" => {
                    cmd.args([
                        "--no-config",
                        "--access-references=no",
                        "--no-video",
                        "--really-quiet",
                        "--",
                    ]);
                }
                _ => {}
            }
            cmd.arg(path.canonicalize()?)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            let child = match interrupt {
                Some(handle) => handle.spawn_file_player(&mut cmd),
                None => cmd.spawn().map(|p| Arc::new(Mutex::new(p))),
            }
            .with_context(|| format!("Could not start {program}"))?;
            let mut player = Self {
                child,
                errors: None,
            };
            let mut pipe = player.child.lock().unwrap().stderr.take().unwrap();
            player.errors = Some(
                thread::Builder::new()
                    .name("audio-diagnostics".into())
                    .spawn(move || {
                        let mut bytes = vec![];
                        pipe.by_ref().take(8192).read_to_end(&mut bytes)?;
                        io::copy(&mut pipe, &mut io::sink())?;
                        Ok(bytes)
                    })?,
            );
            Ok(player)
        }

        pub(crate) fn finished(&mut self) -> Result<bool> {
            let Some(status) = self.child.lock().unwrap().try_wait()? else {
                return Ok(false);
            };
            let Some(reader) = self.errors.take() else {
                return Ok(true);
            };
            let bytes = reader
                .join()
                .map_err(|_| anyhow::anyhow!("Audio diagnostics interrupted."))??;
            let raw = String::from_utf8_lossy(&bytes);
            let detail = crate::sanitize_diagnostic(&raw);
            // ffplay can exit successfully even when it couldn't open the device.
            if raw.contains("Failed to open device")
                || raw.contains("Couldn't open audio device")
                || raw.contains("Failed to initialize audio driver")
            {
                return Err(crate::failure(
                    "device_unavailable",
                    2,
                    &format!("Check your default audio output. {detail}"),
                ));
            }
            anyhow::ensure!(
                status.success() && !raw.contains("Failed to open"),
                "Audio playback failed ({status}). {}",
                if detail.is_empty() {
                    "Check the audio format and output device."
                } else {
                    &detail
                }
            );
            Ok(true)
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            let mut child = self.child.lock().unwrap();
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use rodio::{OutputStream, OutputStreamBuilder, Sink};

    pub(crate) fn available() -> Result<&'static str> {
        Ok("rodio")
    }

    pub(crate) struct Player {
        sink: Sink,
        _stream: OutputStream,
    }

    impl Player {
        pub(crate) fn start(path: &Path, _: Option<&Interrupt>) -> Result<Self> {
            let mut stream = OutputStreamBuilder::open_default_stream()
                .context("Could not open the audio output device")?;
            stream.log_on_drop(false);
            let sink = Sink::connect_new(stream.mixer());
            sink.append(rodio::Decoder::try_from(std::fs::File::open(path)?)?);
            Ok(Self {
                sink,
                _stream: stream,
            })
        }

        pub(crate) fn finished(&mut self) -> Result<bool> {
            Ok(self.sink.empty())
        }
    }
}

pub(super) use platform::{Player, available};
