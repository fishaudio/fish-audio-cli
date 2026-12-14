// The audio callback never blocks on the network. Report a buffer overrun so a
// recording with missing speech cannot be presented as a complete transcript.
#[cfg(any(target_os = "macos", windows))]
mod platform {
    use super::super::input::{Frames, check_rate, mono};
    use anyhow::{Context, Result, bail, ensure};
    use cpal::{
        FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
        traits::{DeviceTrait, HostTrait, StreamTrait},
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::sync::mpsc;

    pub struct Microphone {
        stream: Stream,
        active: Arc<AtomicBool>,
        failed: Arc<AtomicBool>,
    }
    impl Microphone {
        pub fn open() -> Result<(Self, Frames, u32)> {
            let device = cpal::default_host()
                .default_input_device()
                .context("No default microphone. Choose an input device in system settings.")?;
            let supported = device.default_input_config().context(
                "Cannot access the default microphone. Check microphone permission and input settings.",
            )?;
            let config = supported.config();
            let rate = check_rate(config.sample_rate.0)?;
            ensure!(config.channels > 0, "Microphone has no input channels.");
            let (tx, rx) = mpsc::channel(128);
            let failed = Arc::new(AtomicBool::new(false));
            let active = Arc::new(AtomicBool::new(false));
            macro_rules! stream {
                ($t:ty) => {
                    capture::<$t>(&device, &config, tx, failed.clone(), active.clone())
                };
            }
            let stream = match supported.sample_format() {
                SampleFormat::I8 => stream!(i8),
                SampleFormat::I16 => stream!(i16),
                SampleFormat::I24 => stream!(cpal::I24),
                SampleFormat::I32 => stream!(i32),
                SampleFormat::I64 => stream!(i64),
                SampleFormat::U8 => stream!(u8),
                SampleFormat::U16 => stream!(u16),
                SampleFormat::U32 => stream!(u32),
                SampleFormat::U64 => stream!(u64),
                SampleFormat::F32 => stream!(f32),
                SampleFormat::F64 => stream!(f64),
                _ => bail!("Unsupported microphone sample format. Choose a PCM input device."),
            };
            let stream = stream.context(
                "Cannot open microphone. Allow microphone access for this terminal in system settings.",
            )?;
            // Core Audio can start a stream during construction. The callback gate
            // opens only after the service has acknowledged the session.
            stream.pause().context("Cannot prepare microphone.")?;
            Ok((
                Self {
                    stream,
                    failed,
                    active,
                },
                rx,
                rate,
            ))
        }
        pub fn start(&mut self) -> Result<()> {
            self.active.store(true, Ordering::Release);
            self.stream.play().context(
                "Cannot start the microphone. Check the input device and microphone permission.",
            )
        }
        pub fn check(&self) -> Result<()> {
            ensure!(
                !self.failed.load(Ordering::Acquire),
                "Microphone input failed or fell behind the network. The transcript is incomplete."
            );
            Ok(())
        }
    }

    fn capture<T: SizedSample + Copy>(
        device: &cpal::Device,
        config: &StreamConfig,
        tx: mpsc::Sender<Result<Vec<u8>>>,
        failed: Arc<AtomicBool>,
        active: Arc<AtomicBool>,
    ) -> Result<Stream>
    where
        i16: FromSample<T>,
    {
        let channels = config.channels as usize;
        let error_tx = tx.clone();
        let on_error = failed.clone();
        Ok(device.build_input_stream(
            config,
            move |samples: &[T], _| {
                if active.load(Ordering::Acquire)
                    && !samples.is_empty()
                    && !failed.load(Ordering::Relaxed)
                    && tx
                        .try_send(Ok(mono(samples, channels, |s| i16::from_sample_(*s))))
                        .is_err()
                {
                    failed.store(true, Ordering::Release);
                }
            },
            move |_| {
                on_error.store(true, Ordering::Release);
                let _ = error_tx.try_send(Err(anyhow::anyhow!(
                    "Microphone input stopped unexpectedly."
                )));
            },
            None,
        )?)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::super::input::Frames;
    use anyhow::{Context, Result, ensure};
    use std::{
        io::Read,
        os::unix::process::CommandExt,
        process::{Child, Command, Stdio},
        thread,
    };
    use tokio::sync::mpsc;
    pub struct Microphone {
        child: Option<Child>,
        tx: Option<mpsc::Sender<Result<Vec<u8>>>>,
    }
    impl Microphone {
        pub fn open() -> Result<(Self, Frames, u32)> {
            ensure!(
                Command::new("arecord")
                    .arg("--version")
                    .stdout(Stdio::null())
                    .status()
                    .context("Microphone capture needs arecord from alsa-utils.")?
                    .success(),
                "Cannot run arecord."
            );
            let (tx, rx) = mpsc::channel(32);
            Ok((
                Self {
                    child: None,
                    tx: Some(tx),
                },
                rx,
                16000,
            ))
        }
        pub fn start(&mut self) -> Result<()> {
            let mut child = Command::new("arecord")
                .args([
                    "-q",
                    "--period-time=40000",
                    "-t",
                    "raw",
                    "-f",
                    "S16_LE",
                    "-r",
                    "16000",
                    "-c",
                    "1",
                ])
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .context("Cannot start arecord.")?;
            let mut audio = child
                .stdout
                .take()
                .context("Missing microphone input pipe.")?;
            self.child = Some(child);
            let tx = self.tx.take().context("Microphone already started.")?;
            thread::spawn(move || {
                loop {
                    let mut frame = vec![0; 1280];
                    if let Err(e) = audio.read_exact(&mut frame) {
                        let _ = tx.blocking_send(Err(anyhow::Error::from(e)
                            .context("Microphone input ended. Check the ALSA input device.")));
                        break;
                    }
                    if tx.blocking_send(Ok(frame)).is_err() {
                        break;
                    }
                }
            });
            Ok(())
        }
        pub fn check(&self) -> Result<()> {
            Ok(())
        }
    }
    impl Drop for Microphone {
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub(super) use platform::Microphone;
