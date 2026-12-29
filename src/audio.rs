use crate::{Output, auth, media, terminal};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::blocking::{Client, Response, multipart::Form};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
};

#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Replace a span, insert speech, join two clips or continue a prefix
    Infill(Infill),
}

#[derive(clap::Args)]
pub(crate) struct Infill {
    /// Original recording for a timed edit
    #[arg(conflicts_with_all=["prefix","suffix"], required_unless_present="prefix")]
    input: Option<PathBuf>,
    /// Start of the replacement in seconds from the beginning
    #[arg(long, requires = "input", conflicts_with_all = ["start_frame", "end_frame"])]
    start: Option<f64>,
    /// End of the replacement in seconds. Equal to --start for insertion
    #[arg(long, requires = "input", conflicts_with_all = ["start_frame", "end_frame"])]
    end: Option<f64>,
    /// Start of the replacement in 44.1 kHz / 2048-sample frames
    #[arg(long, requires_all = ["input", "end_frame"], conflicts_with_all = ["start", "end"])]
    start_frame: Option<u64>,
    /// End of the replacement in 44.1 kHz / 2048-sample frames
    #[arg(long, requires_all = ["input", "start_frame"], conflicts_with_all = ["start", "end"])]
    end_frame: Option<u64>,
    /// Audio before the generated speech, for continuation or joining
    #[arg(long)]
    prefix: Option<PathBuf>,
    /// Audio after the generated speech, for joining
    #[arg(long, requires = "prefix")]
    suffix: Option<PathBuf>,
    /// Full revised transcript, including the surrounding speech
    #[arg(long, visible_alias = "text")]
    transcript: String,
    /// Output encoding (inferred from -o extension, or wav by default)
    #[arg(long, value_parser = ["wav", "mp3", "pcm", "opus"])]
    format: Option<String>,
    /// Output sample rate in Hz
    #[arg(long)]
    sample_rate: Option<u32>,
    /// MP3 bitrate in kbps (64, 128 or 192)
    #[arg(long)]
    mp3_bitrate: Option<u32>,
    /// Opus bitrate in bps (-1000 for automatic, or 24000/32000/48000/64000)
    #[arg(long, allow_hyphen_values = true)]
    opus_bitrate: Option<i32>,
    /// Request Server-Sent Events to capture splice metadata alongside audio
    #[arg(long)]
    sse: bool,
    /// New .wav, .mp3, .pcm or .opus file. Omit to play a temporary WAV
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Also play the saved output
    #[arg(long)]
    play: bool,
    /// Use FISH_API_KEY with tts:write
    #[arg(long)]
    use_api_key: bool,
}

pub(crate) fn execute(action: Action, json_mode: bool) -> Result<Output> {
    let Action::Infill(args) = action;
    let client = auth::http()?;
    infill(args, &client, auth::ISSUER, json_mode, auth::business_key)
}

fn resolve_format(args: &Infill, json_mode: bool) -> Result<&'static str> {
    let explicit = args.format.as_deref().map(|f| match f {
        "wav" => "wav",
        "mp3" => "mp3",
        "pcm" => "pcm",
        "opus" => "opus",
        _ => unreachable!(),
    });
    let inferred = if let Some(path) = &args.output {
        if path.symlink_metadata().is_ok() {
            return Err(media::invalid(
                "Output already exists. Choose a new filename.",
            ));
        }
        match path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("wav") => Some("wav"),
            Some("mp3") => Some("mp3"),
            Some("pcm") => Some("pcm"),
            Some("opus") => Some("opus"),
            _ => {
                return Err(media::invalid(
                    "Choose a new .wav, .mp3, .pcm or .opus output.",
                ));
            }
        }
    } else {
        if json_mode {
            return Err(media::invalid("Supply -o FILE with --json."));
        }
        None
    };
    let format = match (explicit, inferred) {
        (Some(f), Some(ext)) if f != ext => {
            return Err(media::invalid(&format!(
                "Output filename extension must match --format {f}."
            )));
        }
        (Some(f), _) => f,
        (None, Some(ext)) => ext,
        (None, None) => "wav",
    };
    if let Some(rate) = args.sample_rate {
        let allowed = match format {
            "mp3" => matches!(rate, 32000 | 44100),
            "opus" => rate == 48000,
            _ => matches!(rate, 8000 | 16000 | 24000 | 32000 | 44100),
        };
        if !allowed {
            return Err(media::invalid(
                "Unsupported --sample-rate for this infill format.",
            ));
        }
    }
    if let Some(rate) = args.mp3_bitrate
        && (format != "mp3" || !matches!(rate, 64 | 128 | 192))
    {
        return Err(media::invalid("Use --mp3-bitrate 64, 128 or 192 with MP3."));
    }
    if let Some(rate) = args.opus_bitrate
        && (format != "opus" || !matches!(rate, -1000 | 24000 | 32000 | 48000 | 64000))
    {
        return Err(media::invalid("Invalid Opus bitrate or format."));
    }
    if matches!(format, "pcm" | "opus") && (args.output.is_none() || args.play) {
        return Err(media::invalid(
            "Direct playback supports WAV and MP3. Save PCM or Opus with -o FILE without --play.",
        ));
    }
    Ok(format)
}

fn edit_form(args: &Infill, format: &str) -> Result<Form> {
    if args.transcript.trim().is_empty() {
        return Err(media::invalid("Supply the full revised transcript."));
    }
    let mut form = Form::new()
        .text("transcript", args.transcript.clone())
        .text("format", format.to_owned());
    if let Some(rate) = args.sample_rate {
        form = form.text("sample_rate", rate.to_string());
    }
    if let Some(rate) = args.mp3_bitrate {
        form = form.text("mp3_bitrate", rate.to_string());
    }
    if let Some(rate) = args.opus_bitrate {
        form = form.text("opus_bitrate", rate.to_string());
    }
    if let Some(path) = &args.input {
        if let (Some(start_frame), Some(end_frame)) = (args.start_frame, args.end_frame) {
            if end_frame < start_frame {
                return Err(media::invalid("Use --start-frame <= --end-frame."));
            }
            let (audio, duration) = media::upload(path, true)?;
            let duration = duration.context("Cannot determine recording duration")?;
            let max_frame = (duration * 44100.0 / 2048.0).round() as u64;
            if end_frame > max_frame || (start_frame == 0 && end_frame == max_frame) {
                return Err(media::invalid(
                    "The edit must fit inside the recording and keep some original audio.",
                ));
            }
            form = form
                .part("audio", audio)
                .text("prefix_frames", start_frame.to_string())
                .text("suffix_frames", end_frame.to_string());
        } else {
            let (Some(start), Some(end)) = (args.start, args.end) else {
                return Err(media::invalid(
                    "Supply --start and --end (or --start-frame and --end-frame).",
                ));
            };
            if !start.is_finite() || !end.is_finite() || start < 0.0 || end < start {
                return Err(media::invalid("Use finite seconds with 0 <= start <= end."));
            }
            let (audio, duration) = media::upload(path, true)?;
            let duration = duration.context("Cannot determine recording duration")?;
            // Quantize on the same frame grid as the edit API.
            let frame = |s: f64| (s * 44100.0 / 2048.0).round();
            if frame(end) > frame(duration)
                || (frame(start) == 0.0 && frame(end) == frame(duration))
            {
                return Err(media::invalid(
                    "The edit must fit inside the recording and keep some original audio.",
                ));
            }
            form = form
                .part("audio", audio)
                .text("prefix_seconds", start.to_string())
                .text("suffix_seconds", end.to_string());
        }
    } else {
        let prefix = args.prefix.as_ref().context("Missing prefix clip")?;
        form = form.part("prefix_audio", media::upload(prefix, false)?.0);
        if let Some(suffix) = &args.suffix {
            form = form.part("suffix_audio", media::upload(suffix, false)?.0);
        }
    }
    Ok(form)
}

#[derive(Default)]
struct SseMeta {
    middle_start_seconds: Option<f64>,
    middle_end_seconds: Option<f64>,
    output_frames: Option<u64>,
}

fn read_sse_audio(
    response: Response,
    temp: &mut tempfile::NamedTempFile,
) -> Result<(u64, SseMeta)> {
    let mut reader = BufReader::new(response);
    let mut bytes = 0u64;
    let mut meta = SseMeta::default();
    let mut event_name = String::new();
    let mut data_lines = Vec::new();
    let mut line = String::new();

    // A complete PCM frame can be only a prefix of an unfinished edit.
    // The API uses data-only events, older streams also use named events.
    let mut finished = false;
    let mut flush = |event_name: &mut String, data_lines: &mut Vec<String>| -> Result<()> {
        let kind = std::mem::take(event_name);
        let raw = data_lines.join("\n");
        data_lines.clear();
        if raw.is_empty() || raw == "[DONE]" {
            ensure!(
                kind != "error" && kind != "audio.delta",
                "Infill stream failed. Check team usage before another edit."
            );
            if raw == "[DONE]" || matches!(kind.as_str(), "done" | "audio.done") {
                finished = true;
            }
            return Ok(());
        }
        let payload: Value =
            serde_json::from_str(&raw).context("Invalid SSE event from infill service")?;
        let event = payload["type"].as_str().unwrap_or(&kind);
        if kind == "error" || event == "error" {
            let msg = payload["message"]
                .as_str()
                .or_else(|| payload["error"].as_str())
                .unwrap_or("Infill stream returned an error.");
            bail!("Edit audio: {}", crate::sanitize_diagnostic(msg));
        }
        let terminal = matches!(event, "done" | "audio.done")
            || matches!(kind.as_str(), "done" | "audio.done");
        let chunk = payload["audio_base64"]
            .as_str()
            .or_else(|| payload["delta"].as_str())
            .or_else(|| payload["audio"].as_str());
        if event == "audio.delta" || kind == "audio.delta" {
            ensure!(chunk.is_some(), "Missing infill audio chunk");
        }
        if let Some(chunk) = chunk {
            ensure!(
                !finished && !terminal,
                "Unexpected infill audio after completion. Check team usage before another edit."
            );
            let decoded = STANDARD
                .decode(chunk)
                .context("Invalid base64 audio chunk in infill SSE")?;
            temp.write_all(&decoded)?;
            bytes += decoded.len() as u64;
        }
        finished |= terminal;
        if let Some(v) = payload["middle_start_seconds"].as_f64() {
            meta.middle_start_seconds = Some(v);
        }
        if let Some(v) = payload["middle_end_seconds"].as_f64() {
            meta.middle_end_seconds = Some(v);
        }
        if let Some(v) = payload["output_frames"].as_u64() {
            meta.output_frames = Some(v);
        }
        Ok(())
    };

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .context("Audio SSE stream interrupted. Check team usage before another edit.")?;
        if n == 0 {
            ensure!(
                event_name.is_empty() && data_lines.is_empty(),
                "Incomplete SSE event. Check team usage before another edit."
            );
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            flush(&mut event_name, &mut data_lines)?;
        } else if let Some(ev) = trimmed.strip_prefix("event:") {
            event_name = ev.trim().to_owned();
        } else if let Some(data) = trimmed.strip_prefix("data:") {
            data_lines.push(data.trim_start().to_owned());
        }
    }
    ensure!(
        finished,
        "Incomplete infill stream. Check team usage before another edit."
    );
    ensure!(bytes > 0, "Empty SSE audio stream from infill service");
    Ok((bytes, meta))
}

fn infill(
    args: Infill,
    client: &Client,
    issuer: &str,
    json_mode: bool,
    credential: impl FnOnce(bool, &str) -> Result<String>,
) -> Result<Output> {
    let format = resolve_format(&args, json_mode)?;
    let form = edit_form(&args, format)?;
    let suffix = format!(".{format}");
    let mut builder = tempfile::Builder::new();
    builder.suffix(&suffix);
    let mut temp = if let Some(out) = &args.output {
        builder.tempfile_in(
            out.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
    } else {
        builder.tempfile()?
    };
    let loading = terminal::loading("Editing audio", json_mode);
    let key = credential(args.use_api_key, "tts:write")?;
    let mut req = client
        .post(format!("{issuer}/v1/audio/infill"))
        .header("model", "drama-3")
        .bearer_auth(key)
        .multipart(form);
    if args.sse {
        req = req.header("Accept", "text/event-stream");
    }
    let mut response = auth::send_once(
        req,
        "Edit audio",
        "A repeat request can incur another charge.",
    )?;
    let is_sse = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("text/event-stream"));
    let (bytes, sse_meta) = if is_sse {
        read_sse_audio(response, &mut temp)?
    } else {
        let bytes = io::copy(&mut response, &mut temp)
            .context("Audio transfer interrupted. Check team usage before another edit.")?;
        (bytes, SseMeta::default())
    };
    temp.flush()?;
    let duration = match format {
        "wav" => {
            media::finish_infill_wav(temp.as_file_mut()).context(
                "Invalid or incomplete infill WAV. A repeat request can incur another charge.",
            )?;
            media::validate_output(temp.path(), "wav").context(
                "Invalid or incomplete infill audio. A repeat request can incur another charge.",
            )?
        }
        "mp3" => media::validate_output(temp.path(), "mp3").context(
            "Invalid or incomplete infill audio. A repeat request can incur another charge.",
        )?,
        "pcm" => {
            let rate = args.sample_rate.unwrap_or(44100);
            ensure!(
                bytes > 0 && bytes.is_multiple_of(2),
                "Invalid or incomplete infill PCM. A repeat request can incur another charge."
            );
            bytes as f64 / (2.0 * f64::from(rate))
        }
        "opus" => crate::production::encoded::opus_duration(temp.as_file_mut()).context(
            "Invalid or incomplete infill Opus. A repeat request can incur another charge.",
        )?,
        _ => unreachable!(),
    };
    drop(loading);
    if let Some(path) = &args.output {
        crate::persist_output(temp, path, false)
            .context("Could not save the completed edit without overwriting")?;
        if args.play {
            media::play_file(path)?;
        }
    } else {
        media::play_file(temp.path())?;
    }
    let human = match &args.output {
        Some(path) => format!(
            "Saved {} ({duration:.2} s)",
            terminal::one_line(&path.display().to_string())
        ),
        None => format!("Played edit ({duration:.2} s)"),
    };
    let mut receipt = json!({
        "output": args.output,
        "format": format,
        "duration": duration,
        "bytes": bytes,
        "model": "drama-3"
    });
    if let Some(v) = sse_meta.middle_start_seconds {
        receipt["middle_start_seconds"] = json!(v);
    }
    if let Some(v) = sse_meta.middle_end_seconds {
        receipt["middle_end_seconds"] = json!(v);
    }
    if let Some(v) = sse_meta.output_frames {
        receipt["output_frames"] = json!(v);
    }
    Ok(Output::new(receipt, human))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::test_wav::{tagged, wav};
    use std::{fs, thread, time::Duration};
    use tiny_http::{Response, Server};

    fn edit(input: PathBuf, output: PathBuf) -> Infill {
        Infill {
            input: Some(input),
            start: Some(0.2),
            end: Some(0.7),
            start_frame: None,
            end_frame: None,
            prefix: None,
            suffix: None,
            transcript: "the revised script".into(),
            format: None,
            sample_rate: None,
            mp3_bitrate: None,
            opus_bitrate: None,
            sse: false,
            output: Some(output),
            play: false,
            use_api_key: false,
        }
    }
    #[test]
    fn saves_only_complete_audio_and_finalizes_a_streamed_wav() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.wav");
        let output = dir.path().join("out.wav");
        fs::write(&input, wav(false)).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut truncated = wav(false);
            truncated.truncate(180);
            let mut bad_pcm = wav(true);
            bad_pcm.pop();
            for response in [
                b"gateway error".to_vec(),
                truncated,
                bad_pcm,
                wav(true),
                tagged(true),
            ] {
                let mut r = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                assert_eq!(r.url(), "/v1/audio/infill");
                assert!(
                    r.headers()
                        .iter()
                        .any(|h| h.field.equiv("model") && h.value.as_str() == "drama-3")
                );
                let mut bytes = Vec::new();
                r.as_reader().read_to_end(&mut bytes).unwrap();
                let body = String::from_utf8_lossy(&bytes);
                for text in [
                    "name=\"audio\"",
                    "name=\"transcript\"\r\n\r\nthe revised script",
                    "name=\"prefix_seconds\"\r\n\r\n0.2",
                    "name=\"suffix_seconds\"\r\n\r\n0.7",
                    "name=\"format\"\r\n\r\nwav",
                ] {
                    assert!(body.contains(text));
                }
                r.respond(Response::from_data(response)).unwrap();
            }
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let invoke = || {
            infill(
                edit(input.clone(), output.clone()),
                &client,
                &base,
                true,
                |_, path| {
                    assert_eq!(path, "tts:write");
                    Ok("fixture".into())
                },
            )
        };
        for _ in 0..3 {
            assert!(invoke().is_err());
            assert!(!output.exists());
        }
        let receipt = invoke().unwrap();
        assert_eq!(receipt.data["duration"], 1.0);
        assert_eq!(fs::read(&output).unwrap(), wav(false));
        fs::remove_file(&output).unwrap();
        let receipt = invoke().unwrap();
        assert_eq!(receipt.data["duration"], 1.0);
        assert_eq!(fs::read(&output).unwrap(), tagged(false));
        assert_eq!(fs::read(&input).unwrap(), wav(false));
        worker.join().unwrap();
    }
    #[test]
    fn invalid_ranges_and_destination_fail_before_authentication() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.wav");
        fs::write(&input, wav(false)).unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        for (start, end) in [
            (0.0, 1.0),
            (-1.0, 0.5),
            (0.5, 0.2),
            (0.4, 2.0),
            (f64::NAN, 1.0),
            (0.2, 0.5),
        ] {
            let mut args = edit(input.clone(), input.clone());
            args.start = Some(start);
            args.end = Some(end);
            let err = infill(args, &client, "http://127.0.0.1", true, |_, _| {
                panic!("authorized invalid edit")
            })
            .err()
            .unwrap();
            assert_eq!(err.downcast_ref::<crate::Failure>().unwrap().1, 2);
        }
    }
    #[test]
    fn streamed_input_uses_its_real_length_and_truncated_input_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("source.wav");
        let original = wav(true);
        fs::write(&input, &original).unwrap();
        let (_, duration) = media::upload(&input, true).unwrap();
        assert_eq!(duration, Some(1.0));
        assert_eq!(fs::read(&input).unwrap(), original);
        let mut truncated = wav(false);
        truncated.truncate(1000);
        fs::write(&input, truncated).unwrap();
        assert!(media::upload(&input, false).is_err());
    }

    #[test]
    fn infill_requires_one_complete_stream_before_publishing() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.wav");
        let output = dir.path().join("out.wav");
        let original = tagged(true);
        fs::write(&input, &original).unwrap();
        let chunk = format!("data: {{\"audio\":\"{}\"}}\n\n", STANDARD.encode(&original));
        let done = "data: [DONE]\n\n";
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            for body in [
                chunk.clone(),
                format!("{chunk}{done}{chunk}{done}"),
                format!("{chunk}event: audio.done\n\n{chunk}{done}"),
                format!("{chunk}{done}"),
            ] {
                let request = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                request
                    .respond(Response::from_string(body).with_header(
                        tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                    ))
                    .unwrap();
            }
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let invoke = || {
            let mut args = edit(input.clone(), output.clone());
            args.sse = true;
            infill(args, &client, &base, true, |_, _| Ok("fixture".into()))
        };
        for _ in 0..3 {
            assert!(invoke().is_err());
            assert!(!output.exists());
        }
        invoke().unwrap();
        worker.join().unwrap();
        assert_eq!(fs::read(&input).unwrap(), original);
        assert_eq!(fs::read(&output).unwrap(), tagged(false));
    }

    #[test]
    fn infill_sse_decodes_audio_chunks_and_surfaces_splice_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.wav");
        let output = dir.path().join("out.wav");
        let sample = tagged(true);
        fs::write(&input, &sample).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let encoded = STANDARD.encode(&sample);
        let failures = [
            "",
            "event: audio.delta\n\n",
            "event: audio.delta\ndata: {}\n\n",
            "data: {\"type\":\"error\"}\n\n",
            "event: error\n",
            "event: error\ndata: {}\n\n",
            "event: error\ndata: {\"type\":\"server_error\"}\n\n",
            "event: error\ndata: [DONE]\n\n",
            "event: audio.delta\n",
            "event: audio.delta\ndata: {\"type\":\"audio.delta\",\"audio\":\"AAA=\"}\n",
        ];
        let worker = thread::spawn(move || {
            for ending in failures {
                let r = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                let partial = format!(
                    "event: audio.delta\ndata: {{\"audio_base64\":\"{encoded}\"}}\n\n{ending}"
                );
                r.respond(Response::from_string(partial).with_header(
                    tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                ))
                .unwrap();
            }
            let r = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert!(
                r.headers()
                    .iter()
                    .any(|h| h.field.equiv("Accept") && h.value.as_str() == "text/event-stream")
            );
            let sse = format!(
                "event: audio.delta\ndata: {{\"type\":\"audio.delta\",\"audio_base64\":\"{encoded}\"}}\n\nevent: audio.done\ndata: {{\"type\":\"audio.done\",\"middle_start_seconds\":0.2,\"middle_end_seconds\":0.75,\"output_frames\":22}}\n\n"
            );
            r.respond(Response::from_string(sse).with_header(
                tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
            ))
            .unwrap();
            let current = format!(
                "data: {{\"type\":\"audio.delta\",\"audio\":\"{encoded}\"}}\n\ndata: {{\"type\":\"done\",\"output_frames\":22}}\n\ndata: [DONE]\n\n"
            );
            server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap()
                .respond(Response::from_string(current).with_header(
                    tiny_http::Header::from_bytes("Content-Type", "text/event-stream").unwrap(),
                ))
                .unwrap();
        });
        let invoke = || {
            let mut args = edit(input.clone(), output.clone());
            args.sse = true;
            infill(
                args,
                &Client::builder().no_proxy().build().unwrap(),
                &base,
                true,
                |_, _| Ok("fixture".into()),
            )
        };
        for ending in failures {
            assert!(invoke().is_err(), "accepted incomplete stream: {ending:?}");
            assert!(!output.exists());
        }
        let receipt = invoke().unwrap();
        assert_eq!(receipt.data["middle_start_seconds"], 0.2);
        assert_eq!(receipt.data["middle_end_seconds"], 0.75);
        assert_eq!(receipt.data["output_frames"], 22);
        assert_eq!(fs::read(&output).unwrap(), tagged(false));
        fs::remove_file(&output).unwrap();
        let current = invoke().unwrap();
        worker.join().unwrap();
        assert_eq!(current.data["output_frames"], 22);
        assert_eq!(fs::read(&input).unwrap(), sample);
        assert_eq!(fs::read(&output).unwrap(), tagged(false));
    }
}
