use super::{
    Tts,
    playback::Player,
    preview::{self, Preview},
};
use crate::failure;
use anyhow::{Context, Result, ensure};
use std::{
    collections::VecDeque,
    fmt, fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use symphonia::core::{
    audio::AudioBufferRef,
    codecs::{CODEC_TYPE_MP3, DecoderOptions},
    errors::Error,
    formats::FormatOptions,
    io::{MediaSourceStream, ReadOnlySource},
    meta::MetadataOptions,
    probe::Hint,
};
use tempfile::NamedTempFile;

#[derive(Default)]
struct Resources {
    staged: Option<PathBuf>,
    live_line: bool,
    player: Option<std::sync::Weak<Mutex<std::process::Child>>>,
}

#[derive(Default, Clone)]
pub(crate) struct Interrupt(Arc<Mutex<Resources>>);

impl Interrupt {
    pub(crate) fn install() -> Result<Self> {
        let this = Self::default();
        let handle = this.clone();
        ctrlc::set_handler(move || {
            // ctrlc invokes this on a dedicated thread, including during a blocked HTTP read.
            let mut active = handle.0.lock().unwrap();
            if let Some(path) = active.staged.take() {
                let _ = fs::remove_file(path);
            }
            if let Some(child) = active.player.as_ref().and_then(|p| p.upgrade()) {
                let _ = child.lock().unwrap().kill();
            }
            if active.live_line {
                let _ = writeln!(io::stderr(), "\r\nCancelled.");
            }
            std::process::exit(130);
        })?;
        Ok(this)
    }

    pub(super) fn track_player(&self, child: &Arc<Mutex<std::process::Child>>) {
        self.0.lock().unwrap().player = Some(Arc::downgrade(child));
    }

    pub(crate) fn set_live_line(&self, visible: bool) {
        self.0.lock().unwrap().live_line = visible;
    }

    #[cfg(not(windows))]
    pub(crate) fn run_file_player(
        &self,
        cmd: &mut std::process::Command,
    ) -> io::Result<std::process::Output> {
        use std::process::{Output, Stdio};
        let (child, mut errors) = {
            let mut active = self.0.lock().unwrap();
            let mut child = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            let errors = child.stderr.take().unwrap();
            let child = Arc::new(Mutex::new(child));
            active.player = Some(Arc::downgrade(&child));
            (child, errors)
        };
        let mut stderr = Vec::new();
        errors.read_to_end(&mut stderr)?;
        let status = child.lock().unwrap().wait()?;
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr,
        })
    }
}

#[derive(Debug)]
pub(super) struct PipeClosed;
impl fmt::Display for PipeClosed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Audio pipe closed.")
    }
}
impl std::error::Error for PipeClosed {}

pub(super) struct AudioOutput {
    encoded: Option<super::encoded::Encoded>,
    staged: Option<NamedTempFile>,
    raw: Option<Box<dyn Write>>,
    player: Option<Box<dyn Player>>,
    playback_failed: bool,
    started: Instant,
    ttfa_ms: Option<u64>,
    pub(super) preview: Option<Preview>,
    interrupt: Interrupt,
}

impl AudioOutput {
    pub(super) fn prepare(
        args: &Tts,
        interrupt: Interrupt,
        interactive: bool,
        open: impl FnOnce(&Interrupt) -> Result<Box<dyn Player>>,
    ) -> Result<Self> {
        let started = Instant::now();
        let raw = args.output.as_deref() == Some(Path::new("-"));
        let format = args.options.format;
        let alternative = format != super::options::Format::Mp3;
        let mut staged = None;
        if let Some(path) = args.output.as_deref().filter(|_| !raw) {
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case(format.name()))
            {
                return Err(failure(
                    "invalid_output",
                    2,
                    &format!("Choose an output filename ending in .{}.", format.name()),
                ));
            }
            match path.symlink_metadata() {
                Ok(_) => {
                    return Err(failure(
                        "output_exists",
                        2,
                        "Output already exists. Choose a new filename.",
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.into()),
            }
            let dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut active = interrupt.0.lock().unwrap();
            let temp = NamedTempFile::new_in(dir).context("Cannot create the output file")?;
            active.staged = Some(temp.path().to_owned());
            staged = Some(temp);
        }
        if alternative && staged.is_none() {
            let temp = NamedTempFile::new()?;
            interrupt.0.lock().unwrap().staged = Some(temp.path().to_owned());
            staged = Some(temp);
        }
        let play = args.play || args.output.is_none();
        let native_pcm_stream = cfg!(any(target_os = "macos", windows))
            && matches!(
                format,
                super::options::Format::Wav | super::options::Format::Pcm
            );
        let native_play = !alternative || native_pcm_stream;
        let preview = if interactive && play && native_play {
            Preview::open(started, &args.model, &args.latency, args.voice.as_deref())
        } else {
            None
        };
        interrupt.set_live_line(preview.is_some());
        if interactive && !play {
            eprintln!("Generating speech…");
        }
        let encoded = if alternative {
            Some(super::encoded::Encoded::open(
                format,
                args.options.sample_rate,
                play && !native_pcm_stream,
                &interrupt,
            )?)
        } else {
            None
        };
        let player = if play && native_play {
            Some(open(&interrupt)?)
        } else {
            None
        };
        Ok(Self {
            encoded,
            staged,
            raw: raw.then(|| Box::new(io::stdout()) as Box<dyn Write>),
            player,
            started,
            ttfa_ms: None,
            preview,
            playback_failed: false,
            interrupt,
        })
    }

    pub(super) fn phase(&self, phase: preview::Phase) {
        if let Some(preview) = &self.preview {
            preview.phase(phase);
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some(temp) = &mut self.staged {
            temp.write_all(bytes)
                .context("Saving audio failed. Check team usage before generating again.")?;
        }
        if let Some(out) = &mut self.raw {
            // stdout may be line-buffered. Flush complete frames for live pipes.
            out.write_all(bytes)
                .and_then(|_| out.flush())
                .map_err(|e| {
                    if e.kind() == io::ErrorKind::BrokenPipe {
                        anyhow::Error::new(PipeClosed)
                    } else {
                        e.into()
                    }
                })?;
        }
        Ok(())
    }

    fn play(&mut self, encoded: &[u8], decoded: AudioBufferRef<'_>) -> Result<()> {
        if let Some(player) = &mut self.player {
            let level = self.preview.as_ref().map(|_| preview::level(&decoded));
            if player.frame(encoded, decoded).is_err() {
                self.player.take();
                self.playback_failed = true;
                if self.staged.is_none() && self.raw.is_none() {
                    return Err(failure(
                        "playback_failed",
                        1,
                        "Playback stopped after synthesis started. Check your audio device and team usage.",
                    ));
                }
            } else {
                let ttfa = *self
                    .ttfa_ms
                    .get_or_insert_with(|| self.started.elapsed().as_millis() as u64);
                if let (Some(preview), Some(level)) = (&self.preview, level) {
                    preview.frame(ttfa, level);
                }
            }
        }
        Ok(())
    }

    fn play_pcm(&mut self, samples: &[i16], channels: u16, sample_rate: u32) -> Result<()> {
        if let Some(player) = &mut self.player {
            let level = self
                .preview
                .as_ref()
                .map(|_| preview::level_i16(samples, channels, sample_rate));
            if player.pcm_i16(samples, channels, sample_rate).is_err() {
                self.player.take();
                self.playback_failed = true;
                if self.staged.is_none() && self.raw.is_none() {
                    return Err(failure(
                        "playback_failed",
                        1,
                        "Playback stopped after synthesis started. Check your audio device and team usage.",
                    ));
                }
            } else {
                let ttfa = *self
                    .ttfa_ms
                    .get_or_insert_with(|| self.started.elapsed().as_millis() as u64);
                if let (Some(preview), Some(level)) = (&self.preview, level) {
                    preview.frame(ttfa, level);
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self, path: Option<&Path>) -> Result<()> {
        if let Some(staged) = self.staged.take() {
            if let Some(path) = path {
                if path == Path::new("-") {
                    let mut file = staged.reopen()?;
                    file.rewind()?;
                    if let Err(error) =
                        io::copy(&mut file, self.raw.as_mut().context("Missing audio pipe")?)
                    {
                        if error.kind() == io::ErrorKind::BrokenPipe {
                            return Err(PipeClosed.into());
                        }
                        return Err(error.into());
                    }
                } else {
                    crate::persist_output(staged, path, false)
                        .context("Cannot save generated audio")?;
                }
            }
            self.interrupt.0.lock().unwrap().staged.take();
        }
        if let Some(encoded) = &mut self.encoded {
            self.playback_failed |= encoded.finish().is_err();
        }
        if let Some(player) = &mut self.player {
            self.playback_failed |= player.finish().is_err();
        }
        if self.playback_failed {
            let msg = match path {
                Some(p) if p != Path::new("-") => {
                    format!("Audio saved to {}. Playback failed.", p.display())
                }
                _ => "Synthesis completed. Playback failed.".to_owned(),
            };
            return Err(failure("playback_failed", 1, &msg));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Pending {
    bytes: VecDeque<u8>,
    first_byte_ms: Option<u64>,
}

// Symphonia reads ahead while probing MP3. Keep original bytes (including ID3/Xing)
// until each decoded packet confirms which bytes are ready for a file or stdout.
struct Recording<R> {
    body: R,
    pending: Arc<Mutex<Pending>>,
    started: Instant,
}
impl<R: Read> Read for Recording<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.body.read(buf).map_err(|_| {
            io::Error::other("Audio transfer interrupted. Check team usage before trying again.")
        })?;
        if len > 0 {
            let mut p = self.pending.lock().unwrap();
            p.first_byte_ms
                .get_or_insert_with(|| self.started.elapsed().as_millis() as u64);
            if p.bytes.len() + len > 16 * 1024 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "No decodable MP3 frame within 16 MiB.",
                ));
            }
            p.bytes.extend(&buf[..len]);
        }
        Ok(len)
    }
}

#[derive(Debug)]
pub(super) struct Stats {
    pub bytes: u64,
    pub duration_seconds: f64,
    pub setup_ms: u64,
    pub ttfa_ms: Option<u64>,
    pub first_byte_ms: u64,
    pub first_frame_ms: u64,
    pub receive_ms: u64,
}

enum PcmStream {
    Raw {
        channels: u16,
        rate: u32,
        odd: Option<u8>,
    },
    WavHeader {
        buf: Vec<u8>,
        channels: u16,
        rate: u32,
    },
}

impl PcmStream {
    fn new(format: super::options::Format, default_rate: u32) -> Self {
        match format {
            super::options::Format::Wav => Self::WavHeader {
                buf: Vec::with_capacity(64),
                channels: 1,
                rate: default_rate,
            },
            _ => Self::Raw {
                channels: 1,
                rate: default_rate,
                odd: None,
            },
        }
    }

    fn push(&mut self, incoming: &[u8]) -> Option<(Vec<i16>, u16, u32)> {
        let mut pcm_slice: Vec<u8> = Vec::new();
        match self {
            Self::WavHeader {
                buf,
                channels,
                rate,
            } => {
                buf.extend_from_slice(incoming);
                if buf.len() < 12 || &buf[..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
                    return None;
                }
                let mut pos = 12;
                let mut parsed_fmt = false;
                while pos + 8 <= buf.len() {
                    let id = &buf[pos..pos + 4];
                    let size =
                        u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap()) as usize;
                    if id == b"fmt " {
                        if pos + 8 + size.min(16) > buf.len() {
                            return None;
                        }
                        if size >= 16 {
                            let ch =
                                u16::from_le_bytes(buf[pos + 10..pos + 12].try_into().unwrap());
                            let sr =
                                u32::from_le_bytes(buf[pos + 12..pos + 16].try_into().unwrap());
                            if ch > 0 && sr > 0 {
                                *channels = ch;
                                *rate = sr;
                                parsed_fmt = true;
                            }
                        }
                        let next = pos + 8 + size + (size % 2);
                        if next > buf.len() {
                            return None;
                        }
                        pos = next;
                    } else if id == b"data" {
                        if !parsed_fmt {
                            return None;
                        }
                        let ch = *channels;
                        let sr = *rate;
                        pcm_slice.extend_from_slice(&buf[pos + 8..]);
                        *self = Self::Raw {
                            channels: ch,
                            rate: sr,
                            odd: None,
                        };
                        break;
                    } else {
                        let next = pos + 8 + size + (size % 2);
                        if next > buf.len() {
                            return None;
                        }
                        pos = next;
                    }
                }
                if matches!(self, Self::WavHeader { .. }) {
                    return None;
                }
            }
            Self::Raw { .. } => {
                pcm_slice.extend_from_slice(incoming);
            }
        }
        let Self::Raw {
            channels,
            rate,
            odd,
        } = self
        else {
            return None;
        };
        let mut bytes = Vec::with_capacity(pcm_slice.len() + usize::from(odd.is_some()));
        if let Some(b) = odd.take() {
            bytes.push(b);
        }
        bytes.extend_from_slice(&pcm_slice);
        if bytes.len() % 2 == 1 {
            *odd = bytes.pop();
        }
        if bytes.is_empty() {
            return None;
        }
        let samples: Vec<i16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c))
            .collect();
        Some((samples, *channels, *rate))
    }
}

pub(super) fn stream<R: Read + Send + Sync + 'static>(
    body: R,
    out: &mut AudioOutput,
    started: Instant,
) -> Result<Stats> {
    if out.encoded.is_some() {
        let format = out.encoded.as_ref().unwrap().format;
        let default_rate = out.encoded.as_ref().unwrap().rate;
        let native_pcm = out.player.is_some();
        let mut pcm_parser = native_pcm.then(|| PcmStream::new(format, default_rate));
        let mut body = body;
        let mut first = None;
        let mut first_frame_ms = None;
        let mut buffer = [0u8; 16384];
        loop {
            let n = body.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            first.get_or_insert_with(|| started.elapsed().as_millis() as u64);
            out.staged
                .as_mut()
                .context("Missing audio staging file")?
                .as_file_mut()
                .write_all(&buffer[..n])?;
            if let Some(parser) = &mut pcm_parser {
                if let Some((samples, channels, rate)) = parser.push(&buffer[..n]) {
                    first_frame_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
                    out.play_pcm(&samples, channels, rate)?;
                }
            } else if !out.playback_failed
                && let Some(encoder) = &mut out.encoded
            {
                out.playback_failed = encoder.play(&buffer[..n]).is_err();
            }
        }
        let first_byte_ms = first.context("Empty audio response")?;
        let file = out
            .staged
            .as_mut()
            .context("Missing audio staging file")?
            .as_file_mut();
        let duration_seconds = out.encoded.as_ref().unwrap().validate(file)?;
        return Ok(Stats {
            bytes: file.metadata()?.len(),
            duration_seconds,
            setup_ms: started.saturating_duration_since(out.started).as_millis() as u64,
            ttfa_ms: out.ttfa_ms,
            first_byte_ms,
            first_frame_ms: first_frame_ms.unwrap_or(0),
            receive_ms: started.elapsed().as_millis() as u64,
        });
    }
    let pending = Arc::new(Mutex::new(Pending::default()));
    let reader = ReadOnlySource::new(Recording {
        body,
        pending: pending.clone(),
        started,
    });
    let source = MediaSourceStream::new(Box::new(reader), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(
            Hint::new().with_extension("mp3"),
            source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("Invalid or interrupted MP3 response. Check team usage before trying again.")?
        .format;
    let track = format.default_track().context("Audio has no track")?;
    ensure!(
        track.codec_params.codec == CODEC_TYPE_MP3,
        "Expected MP3 audio."
    );
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut bytes = 0;
    let mut duration_seconds = 0.0;
    let mut first_frame_ms = None;
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        };
        let decoded = decoder.decode(&packet).context("Invalid MP3 frame")?;
        duration_seconds += decoded.frames() as f64 / f64::from(decoded.spec().rate);
        first_frame_ms.get_or_insert_with(|| started.elapsed().as_millis() as u64);
        let frame = packet.buf();
        {
            let mut p = pending.lock().unwrap();
            let buffered = p.bytes.make_contiguous();
            let start = buffered
                .windows(frame.len())
                .position(|w| w == frame)
                .context("Cannot locate decoded MP3 frame")?;
            let end = start + frame.len();
            out.write(&buffered[..end])?;
            bytes += end as u64;
            p.bytes.drain(..end);
        }
        out.play(frame, decoded)?;
    }
    let first_frame_ms = first_frame_ms.context("No playable MP3 frames received.")?;
    let mut p = pending.lock().unwrap();
    let tail = p.bytes.make_contiguous();
    ensure!(
        tail.iter().all(|&b| b == 0) || (tail.len() == 128 && tail.starts_with(b"TAG")),
        "Incomplete MP3 response. Check team usage before trying again."
    );
    out.write(tail)?;
    Ok(Stats {
        bytes: bytes + tail.len() as u64,
        duration_seconds,
        setup_ms: started.saturating_duration_since(out.started).as_millis() as u64,
        ttfa_ms: out.ttfa_ms,
        first_byte_ms: p.first_byte_ms.unwrap_or(0),
        first_frame_ms,
        receive_ms: started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    const TONE: &[u8] = include_bytes!("../../tests/fixtures/tone.mp3");

    fn args(path: PathBuf, play: bool) -> Tts {
        Tts {
            action: None,
            options: Default::default(),
            text: Some("hello".into()),
            file: None,
            stdin: false,
            model: "s3-pro".into(),
            latency: "balanced".into(),
            voice: None,
            timestamps: false,
            live: false,
            dictionaries: vec![],
            output: Some(path),
            play,
            srt: None,
            vtt: None,
            use_api_key: true,
        }
    }
    fn raw(writer: impl Write + 'static) -> AudioOutput {
        AudioOutput {
            encoded: None,
            raw: Some(Box::new(writer)),
            staged: None,
            player: None,
            started: Instant::now(),
            ttfa_ms: None,
            preview: None,
            playback_failed: false,
            interrupt: Interrupt::default(),
        }
    }

    #[test]
    fn raw_pipe_preserves_metadata_and_closed_pipe_ends_synthesis() {
        let mut sample = b"ID3\x04\0\0\0\0\0\x10TIT2\0\0\0\x06\0\0\x03Hello".to_vec();
        sample.extend(TONE);
        let (mut input, writer) = std::io::pipe().unwrap();
        let mut out = raw(writer);
        let stats = stream(Cursor::new(sample.clone()), &mut out, Instant::now()).unwrap();
        out.finish(Some(Path::new("-"))).unwrap();
        let mut received = Vec::new();
        input.read_to_end(&mut received).unwrap();
        assert_eq!(received, sample);
        assert_eq!(stats.bytes as usize, received.len());

        let (input, writer) = std::io::pipe().unwrap();
        drop(input);
        assert!(
            stream(Cursor::new(TONE), &mut raw(writer), Instant::now())
                .unwrap_err()
                .is::<PipeClosed>()
        );
    }

    #[test]
    fn incomplete_or_failed_transfer_removes_staging() {
        struct Interrupted;
        impl Read for Interrupted {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("test transfer interrupted"))
            }
        }
        for reader in [
            Box::new(Cursor::new(&TONE[..TONE.len() - 1])) as Box<dyn Read + Send + Sync>,
            Box::new(Cursor::new(TONE).chain(Interrupted)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let args = args(dir.path().join("out.mp3"), false);
            let mut out =
                AudioOutput::prepare(&args, Interrupt::default(), false, |_| unreachable!())
                    .unwrap();
            assert!(stream(reader, &mut out, Instant::now()).is_err());
            drop(out);
            assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn failed_playback_preserves_explicit_file_and_reports_failure() {
        struct Failed;
        impl Player for Failed {
            fn frame(&mut self, _: &[u8], _: AudioBufferRef<'_>) -> Result<()> {
                anyhow::bail!("device disconnected")
            }
            fn finish(&mut self) -> Result<()> {
                unreachable!()
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.mp3");
        let args = args(path.clone(), true);
        let mut out =
            AudioOutput::prepare(&args, Interrupt::default(), false, |_| Ok(Box::new(Failed)))
                .unwrap();
        stream(Cursor::new(TONE), &mut out, Instant::now()).unwrap();
        assert_eq!(
            out.finish(Some(&path))
                .unwrap_err()
                .downcast_ref::<crate::Failure>()
                .unwrap()
                .0,
            "playback_failed"
        );
        assert_eq!(std::fs::read(path).unwrap(), TONE);
    }

    #[test]
    fn failed_file_write_cleans_staging_and_a_racing_file_is_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("take.mp3");
        let args = args(path.clone(), false);
        let destination = || {
            AudioOutput::prepare(&args, Interrupt::default(), false, |_| unreachable!()).unwrap()
        };

        let mut out = destination();
        let (_, temp_path) = out.staged.take().unwrap().into_parts();
        let read_only = fs::File::open(&temp_path).unwrap();
        out.staged = Some(NamedTempFile::from_parts(read_only, temp_path));
        assert!(stream(Cursor::new(TONE), &mut out, Instant::now()).is_err());
        drop(out);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);

        let mut out = destination();
        stream(Cursor::new(TONE), &mut out, Instant::now()).unwrap();
        fs::write(&path, b"existing take").unwrap();
        assert!(out.finish(Some(&path)).is_err());
        assert_eq!(fs::read(path).unwrap(), b"existing take");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn interrupt_cleans_a_partial_file_and_returns_130() {
        use std::{
            process::{Command, Stdio},
            thread,
            time::Duration,
        };
        const CHILD: &str = "FISHAUDIO_TEST_INTERRUPT_DIR";
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            let args = args(dir.join("partial.mp3"), false);
            let mut out = AudioOutput::prepare(
                &args,
                Interrupt::install().unwrap(),
                false,
                |_| unreachable!(),
            )
            .unwrap();
            out.write(TONE).unwrap();
            fs::write(dir.join("ready"), b"").unwrap();
            thread::sleep(Duration::from_secs(10));
            panic!("expected interrupt");
        }
        let dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "production::audio::tests::interrupt_cleans_a_partial_file_and_returns_130",
            ])
            .env(CHILD, dir.path())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        while !dir.path().join("ready").exists() {
            assert!(started.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(10));
        }
        // The test subprocess has already installed its handler and written staging bytes.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        assert_eq!(child.wait().unwrap().code(), Some(130));
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        assert!(dir.path().join("ready").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn persist_output_applies_default_umask_mode_0644() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("output.mp3");
        let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"audio").unwrap();
        crate::persist_output(staged, &dest, false).unwrap();
        let mode = dest.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }

    #[test]
    fn wav_stream_handles_split_samples_and_saves_complete_audio() {
        struct CapturePlayer(Vec<i16>, u16, u32);
        impl Player for CapturePlayer {
            fn frame(&mut self, _: &[u8], _: AudioBufferRef<'_>) -> Result<()> {
                unreachable!()
            }
            fn pcm_i16(&mut self, samples: &[i16], channels: u16, rate: u32) -> Result<()> {
                self.0.extend_from_slice(samples);
                self.1 = channels;
                self.2 = rate;
                Ok(())
            }
            fn finish(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend(44u32.to_le_bytes()); // 36 + 8 bytes of PCM
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]); // PCM, mono
        wav.extend(16000u32.to_le_bytes());
        wav.extend(32000u32.to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend(8u32.to_le_bytes());
        for sample in [100i16, -200, 300, -400] {
            wav.extend(sample.to_le_bytes());
        }
        // Verify PcmStream handles split across header + odd byte boundaries
        let mut parser = PcmStream::new(super::super::options::Format::Wav, 44100);
        assert!(parser.push(&wav[..20]).is_none());
        let first = parser.push(&wav[20..47]).unwrap(); // 3 bytes into data (1 sample + 1 odd byte)
        assert_eq!(first, (vec![100], 1, 16000));
        let second = parser.push(&wav[47..]).unwrap(); // remaining 5 bytes -> 3 samples
        assert_eq!(second, (vec![-200, 300, -400], 1, 16000));

        // Exercise the native player where available and the save-only path on Linux.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native.wav");
        let native_playback = cfg!(any(target_os = "macos", windows));
        let mut tts = args(path.clone(), native_playback);
        tts.options.format = super::super::options::Format::Wav;
        tts.options.sample_rate = Some(16000);
        let mut out = AudioOutput::prepare(&tts, Interrupt::default(), false, |_| {
            Ok(Box::new(CapturePlayer(Vec::new(), 0, 0)))
        })
        .unwrap();
        let stats = stream(Cursor::new(wav.clone()), &mut out, Instant::now()).unwrap();
        assert_eq!(stats.ttfa_ms.is_some(), native_playback);
        out.finish(Some(&path)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), wav);
    }
}
