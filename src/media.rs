mod compare;
mod doctor;
mod player;
#[cfg(test)]
pub(crate) mod test_wav;
pub(crate) use compare::compare;
pub(crate) use doctor::Doctor;

use crate::{
    Output, failure,
    production::Interrupt,
    terminal::{self, preview},
};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::multipart::Part;
use std::{
    fs::File,
    io::{self, IsTerminal, Read, Seek, SeekFrom, Write},
    path::Path,
};
use symphonia::core::{
    errors::Error,
    formats::{FormatOptions, FormatReader},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};

fn inspect(path: &Path) -> Result<(u64, Option<std::time::Duration>)> {
    let name = terminal::one_line(&path.to_string_lossy());
    let metadata = path
        .metadata()
        .map_err(|err| invalid(&format!("Cannot open {name}: {err}")))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(invalid(&format!(
            "Choose a nonempty local audio file: {name}"
        )));
    }
    let file = File::open(path).map_err(|err| invalid(&format!("Cannot open {name}: {err}")))?;
    let duration = probe(file, path, false).map_err(|_| {
        invalid(&format!(
            "Cannot read an audio track from {name}. Try an MP3 or WAV file."
        ))
    })?;
    Ok((
        metadata.len(),
        duration.and_then(|secs| std::time::Duration::try_from_secs_f64(secs).ok()),
    ))
}

pub(crate) fn play_local(path: &Path, json: bool) -> Result<Option<Output>> {
    let name = path.display();
    let (bytes, duration) = inspect(path)?;
    let panel = if !json && io::stdout().is_terminal() && terminal::can_redraw_stderr() {
        let filename = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        preview::local_file(
            &filename,
            bytes,
            duration,
            file_levels(path).ok().into_iter().flatten(),
        )
    } else {
        None
    };
    let interrupt = panel.as_ref().map(|_| Interrupt::install()).transpose()?;
    if let Some(interrupt) = &interrupt {
        interrupt.set_live_line(true);
    }
    play_file_with_interrupt(path, interrupt.as_ref())
        .map_err(|err| failure("playback_failed", 1, &format!("{err:#}")))?;
    if panel.is_some_and(terminal::Animation::complete) {
        return Ok(None);
    }
    Ok(Some(Output::new(
        serde_json::json!({"played":true, "path":path.to_string_lossy()}),
        format!("Played {}", terminal::one_line(&name.to_string())),
    )))
}

pub(crate) fn play_file(path: &Path) -> Result<()> {
    play_file_with_interrupt(path, None)
}

fn play_file_with_interrupt(path: &Path, interrupt: Option<&Interrupt>) -> Result<()> {
    let mut audio = player::Player::start(path, interrupt)?;
    while !audio.finished()? {
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    Ok(())
}

pub(crate) fn validate_wav(bytes: &[u8]) -> Result<()> {
    validate_wav_chunks(&mut io::Cursor::new(bytes))
}

fn validate_wav_chunks(reader: &mut (impl Read + Seek)) -> Result<()> {
    let len = reader.seek(SeekFrom::End(0))?;
    reader.rewind()?;
    let mut header = [0; 12];
    reader.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"RIFF"
            && &header[8..] == b"WAVE"
            && u64::from(u32::from_le_bytes(header[4..8].try_into()?)) + 8 == len,
        "Invalid or incomplete WAV"
    );
    let (mut format, mut audio) = (false, false);
    while reader.stream_position()? < len {
        let mut chunk = [0; 8];
        reader.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes(chunk[4..].try_into()?));
        let next = reader.stream_position()? + size + size % 2;
        ensure!(next <= len, "Incomplete WAV chunk");
        if &chunk[..4] == b"fmt " {
            ensure!(size >= 16, "Invalid WAV format");
            let mut fmt = [0; 16];
            reader.read_exact(&mut fmt)?;
            format = fmt[2..4] != [0, 0] && fmt[4..8] != [0; 4];
        } else if &chunk[..4] == b"data" {
            audio |= size != 0;
        }
        reader.seek(SeekFrom::Start(next))?;
    }
    ensure!(format && audio, "WAV has no playable audio");
    Ok(())
}

struct StreamedPcm {
    data_header: u32,
    data_len: u32,
    seconds: f64,
}

// TTS and infill put a placeholder in both lengths until the stream ends.
// RIFF counts from byte 8, so its size minus the data size is exactly the
// offset of the data chunk header, including all preceding padded chunks.
fn streamed_pcm(file: &mut File) -> Result<Option<StreamedPcm>> {
    const STREAM_DATA: u32 = 0xffff_ff00;
    file.rewind()?;
    let mut header = [0; 36];
    file.read_exact(&mut header)?;
    let riff = u32::from_le_bytes(header[4..8].try_into()?);
    if &header[..4] != b"RIFF"
        || &header[8..16] != b"WAVEfmt "
        || riff < STREAM_DATA + 36
        || header[16..20] != 16u32.to_le_bytes()
        || header[20..22] != 1u16.to_le_bytes()
    {
        return Ok(None);
    }
    let len = file.metadata()?.len();
    if len == u64::from(riff) + 8 {
        return Ok(None);
    }
    let data_header = riff - STREAM_DATA;
    // Verify the chunk boundaries instead of searching inside opaque metadata.
    let mut offset = 36u64;
    loop {
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let size = u32::from_le_bytes(chunk[4..].try_into()?);
        if &chunk[..4] == b"data" {
            ensure!(
                offset == u64::from(data_header) && size == STREAM_DATA,
                "Invalid streamed WAV lengths"
            );
            break;
        }
        offset += 8 + u64::from(size) + u64::from(size % 2);
        ensure!(
            &chunk[..4] != b"fmt " && offset <= u64::from(data_header),
            "Invalid streamed WAV chunk"
        );
        file.seek(SeekFrom::Start(offset))?;
    }
    // The RIFF length field excludes its own eight-byte prefix.
    let riff_len = u32::try_from(len - 8).context("WAV is too large for RIFF")?;
    let data_len = riff_len
        .checked_sub(data_header)
        .context("Incomplete streamed WAV")?;
    let block = u32::from(u16::from_le_bytes(header[32..34].try_into()?));
    let hz = u32::from_le_bytes(header[24..28].try_into()?);
    let channels = u32::from(u16::from_le_bytes(header[22..24].try_into()?));
    let bits = u32::from(u16::from_le_bytes(header[34..36].try_into()?));
    let byte_rate = u32::from_le_bytes(header[28..32].try_into()?);
    ensure!(
        hz > 0
            && block > 0
            && channels * bits.div_ceil(8) == block
            && hz.checked_mul(block) == Some(byte_rate),
        "Invalid PCM format"
    );
    ensure!(
        data_len > 0 && data_len.is_multiple_of(block),
        "Incomplete streamed PCM frame"
    );
    Ok(Some(StreamedPcm {
        data_header,
        data_len,
        seconds: f64::from(data_len / block) / f64::from(hz),
    }))
}

pub(crate) fn finish_infill_wav(file: &mut File) -> Result<()> {
    if let Some(stream) = streamed_pcm(file)? {
        // A finalized RIFF chunk must end on a word boundary.
        ensure!(stream.data_len.is_multiple_of(2), "Missing WAV padding");
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&(stream.data_len + stream.data_header).to_le_bytes())?;
        file.seek(SeekFrom::Start(u64::from(stream.data_header) + 4))?;
        file.write_all(&stream.data_len.to_le_bytes())?;
        file.flush()?;
    }
    validate_wav_chunks(file)
}

pub(crate) fn invalid(message: &str) -> anyhow::Error {
    failure("invalid_input", 2, message)
}

fn audio_track(file: File, path: &Path) -> Result<(Box<dyn FormatReader>, usize)> {
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let reader = symphonia::default::get_probe()
        .format(
            &hint,
            stream,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?
        .format;
    let index = reader
        .tracks()
        .iter()
        .position(|track| {
            track.codec_params.sample_rate.is_some() || track.codec_params.channels.is_some()
        })
        .context("Missing audio track")?;
    Ok((reader, index))
}

// Meter the same track as the probe. Playback still works if only the system player
// has a decoder for this codec; the panel then displays elapsed time without a meter.
fn file_levels(path: &Path) -> Result<impl Iterator<Item = (std::time::Duration, u8)> + use<>> {
    let (mut reader, index) = audio_track(File::open(path)?, path)?;
    let track = &reader.tracks()[index];
    let id = track.id;
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &Default::default())?;
    Ok(std::iter::from_fn(move || {
        loop {
            let packet = reader.next_packet().ok()?;
            if packet.track_id() == id {
                return decoder
                    .decode(&packet)
                    .ok()
                    .map(|audio| preview::level(&audio));
            }
        }
    })
    .fuse())
}

fn probe(file: File, path: &Path, need_duration: bool) -> Result<Option<f64>> {
    let (mut reader, index) = audio_track(file, path)?;
    let track = &reader.tracks()[index];
    let track_id = track.id;
    let params = &track.codec_params;
    let scale = params.time_base.or_else(|| {
        params
            .sample_rate
            .map(|s| symphonia::core::units::TimeBase::new(1, s))
    });
    let duration = params
        .n_frames
        .zip(scale)
        .map(|(n, s)| s.calc_time(n))
        .map(|t| t.seconds as f64 + t.frac);
    let mut last = 0;
    loop {
        match reader.next_packet() {
            Ok(packet) if packet.track_id() == track_id && !packet.buf().is_empty() => {
                if !need_duration || duration.is_some_and(|s| s > 0.0) {
                    return Ok(duration);
                }
                last = last.max(packet.ts().saturating_add(packet.dur()));
            }
            Ok(_) => {}
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(last > 0, "Audio track is empty");
    let time = scale.context("Audio duration unavailable")?.calc_time(last);
    Ok(Some(time.seconds as f64 + time.frac))
}

pub(crate) fn open_recording(path: &Path) -> Result<(File, Option<f64>)> {
    let bad =
        || invalid("Choose a readable, nonempty audio recording such as WAV, MP3, FLAC or M4A.");
    if !path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Err(bad());
    }
    let mut file = File::open(path).map_err(|_| bad())?;
    let mut head = [0; 12];
    file.read_exact(&mut head).map_err(|_| bad())?;
    file.rewind()?;
    let mut duration = None;
    if &head[..4] == b"RIFF" && &head[8..] == b"WAVE" {
        duration = streamed_pcm(&mut file)
            .map_err(|_| bad())?
            .map(|stream| stream.seconds);
        if duration.is_none() {
            validate_wav_chunks(&mut file).map_err(|_| bad())?;
        }
    }
    file.rewind()?;
    Ok((file, duration))
}

pub(crate) fn upload(path: &Path, need_duration: bool) -> Result<(Part, Option<f64>)> {
    let (mut file, streamed_duration) = open_recording(path)?;
    let duration = match streamed_duration {
        Some(seconds) => Some(seconds),
        None => probe(file.try_clone()?, path, need_duration).map_err(|_| {
            invalid("Choose a readable, nonempty audio recording such as WAV, MP3, FLAC or M4A.")
        })?,
    };
    file.rewind()?;
    let len = file.metadata()?.len();
    let name = path
        .file_name()
        .and_then(|p| p.to_str())
        .unwrap_or("recording")
        .to_owned();
    Ok((
        Part::reader_with_length(file, len).file_name(name),
        duration,
    ))
}

// The staged file is always seekable. Decode every packet before making the
// output visible, even when a gateway returned an error page with status 200.
pub(crate) fn validate_output(path: &Path, format: &str) -> Result<f64> {
    use symphonia::core::codecs::{CODEC_TYPE_MP3, DecoderOptions};
    let file = File::open(path)?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut reader = symphonia::default::get_probe()
        .format(
            Hint::new().with_extension(format),
            stream,
            &Default::default(),
            &Default::default(),
        )?
        .format;
    let track = reader.default_track().context("No audio track")?;
    ensure!(
        format != "mp3" || track.codec_params.codec == CODEC_TYPE_MP3,
        "Expected MP3 audio"
    );
    let mut decoder =
        symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut seconds = 0.0;
    loop {
        match reader.next_packet() {
            Ok(packet) => {
                let samples = decoder.decode(&packet)?;
                seconds += samples.frames() as f64 / f64::from(samples.spec().rate);
            }
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(seconds.is_finite() && seconds > 0.0, "Empty audio");
    Ok(seconds)
}
