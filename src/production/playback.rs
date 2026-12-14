use super::audio::Interrupt;
use crate::failure;
use anyhow::Result;
use symphonia::core::audio::AudioBufferRef;

pub(super) trait Player {
    fn frame(&mut self, encoded: &[u8], samples: AudioBufferRef<'_>) -> Result<()>;
    fn pcm_i16(&mut self, _samples: &[i16], _channels: u16, _sample_rate: u32) -> Result<()> {
        Ok(())
    }
    fn finish(&mut self) -> Result<()>;
}

#[cfg(any(target_os = "macos", windows))]
mod backend {
    use super::*;
    use rodio::{OutputStream, OutputStreamBuilder, Sink, buffer::SamplesBuffer};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::Duration,
    };
    use symphonia::core::audio::SampleBuffer;

    struct Speaker {
        sink: Sink,
        _stream: OutputStream,
        device_failed: Arc<AtomicBool>,
    }
    impl Speaker {
        fn check_device(&self) -> Result<()> {
            anyhow::ensure!(
                !self.device_failed.load(Ordering::Relaxed),
                "Audio output device disconnected."
            );
            Ok(())
        }
    }
    impl Player for Speaker {
        fn frame(&mut self, _: &[u8], audio: AudioBufferRef<'_>) -> Result<()> {
            // Backpressure bounds queued PCM when the service runs faster than playback.
            while self.sink.len() >= 24 {
                self.check_device()?;
                thread::sleep(Duration::from_millis(8));
            }
            self.check_device()?;
            let spec = *audio.spec();
            let mut pcm = SampleBuffer::<f32>::new(audio.frames() as u64, spec);
            pcm.copy_interleaved_ref(audio);
            self.sink.append(SamplesBuffer::new(
                spec.channels.count() as u16,
                spec.rate,
                pcm.samples().to_vec(),
            ));
            Ok(())
        }

        fn pcm_i16(&mut self, samples: &[i16], channels: u16, sample_rate: u32) -> Result<()> {
            while self.sink.len() >= 24 {
                self.check_device()?;
                thread::sleep(Duration::from_millis(8));
            }
            self.check_device()?;
            let float_samples: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
            self.sink
                .append(SamplesBuffer::new(channels, sample_rate, float_samples));
            Ok(())
        }

        fn finish(&mut self) -> Result<()> {
            while !self.sink.empty() {
                self.check_device()?;
                thread::sleep(Duration::from_millis(8));
            }
            self.check_device()
        }
    }

    pub(in crate::production) fn open(_: &Interrupt) -> Result<Box<dyn Player>> {
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        let mut stream = OutputStreamBuilder::from_default_device()
            .and_then(|builder| {
                builder
                    .with_error_callback(move |_| flag.store(true, Ordering::Relaxed))
                    .open_stream_or_fallback()
            })
            .map_err(|_| {
                failure(
                    "player_unavailable",
                    2,
                    "Cannot open an audio output device. Connect one or save with -o FILE.mp3.",
                )
            })?;
        stream.log_on_drop(false);
        Ok(Box::new(Speaker {
            sink: Sink::connect_new(stream.mixer()),
            _stream: stream,
            device_failed: failed,
        }))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod backend {
    use super::*;
    use std::{
        io::Write,
        process::{Child, ChildStdin, Command, Stdio},
        sync::{Arc, Mutex},
        thread,
        time::Duration,
    };

    struct PipePlayer {
        child: Arc<Mutex<Child>>,
        stdin: Option<ChildStdin>,
    }
    impl Player for PipePlayer {
        fn frame(&mut self, encoded: &[u8], _: AudioBufferRef<'_>) -> Result<()> {
            self.stdin.as_mut().unwrap().write_all(encoded)?;
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            drop(self.stdin.take());
            loop {
                if let Some(status) = self.child.lock().unwrap().try_wait()? {
                    anyhow::ensure!(status.success(), "Audio player exited unsuccessfully.");
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    impl Drop for PipePlayer {
        fn drop(&mut self) {
            let mut child = self.child.lock().unwrap();
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    pub(in crate::production) fn open(interrupt: &Interrupt) -> Result<Box<dyn Player>> {
        for (program, args) in [
            (
                "ffplay",
                &[
                    "-nodisp",
                    "-autoexit",
                    "-loglevel",
                    "error",
                    "-f",
                    "mp3",
                    "-probesize",
                    "32",
                    "-analyzeduration",
                    "0",
                    "-i",
                    "pipe:0",
                ][..],
            ),
            (
                "mpv",
                &[
                    "--no-video",
                    "--no-terminal",
                    "--cache=no",
                    "--demuxer-lavf-format=mp3",
                    "-",
                ][..],
            ),
        ] {
            if let Ok(mut child) = Command::new(program)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                let stdin = child.stdin.take();
                let child = Arc::new(Mutex::new(child));
                interrupt.track_player(&child);
                return Ok(Box::new(PipePlayer { child, stdin }));
            }
        }
        Err(failure(
            "player_unavailable",
            2,
            "Install ffplay or mpv, or save with -o FILE.mp3.",
        ))
    }
}
pub(super) use backend::open;
