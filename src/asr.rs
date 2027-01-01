mod realtime;
pub(crate) use realtime::RecordingSource;

use crate::{Output, auth, media, terminal};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::{Client, multipart::Form};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

#[derive(clap::Args)]
#[command(
    args_conflicts_with_subcommands = true,
    after_long_help = "Examples:
  fa asr models
  fa asr recording.wav
  fa asr meeting.wav --model transcribe-2-pro --timestamps --diarize true --keyterm Fish --json
  fa asr --live recording.mp3 --language zh
  fa asr --live recording.mp3 --verbatim false --diarize true --diarization-mode standard
  fa asr --mic --language zh
  fa asr --live recording.wav --jsonl

File requests for transcribe-1 now use transcribe-2-pro and its rates.
Batch JSON includes text, segments and available speaker_turns. Use --use-api-key for CI. Live recognition uses the selected team's API credit. Disconnected sessions are not replayed automatically. Ctrl-C finishes microphone input and collects the final transcript."
)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Option<crate::engines::AsrAction>,
    /// Recording to transcribe
    #[arg(required_unless_present = "mic", conflicts_with = "mic")]
    input: Option<PathBuf>,
    /// Stream a recording at playback speed and show transcripts as they arrive
    #[arg(long)]
    live: bool,
    /// Transcribe the default microphone live. Press Ctrl-C to finish
    #[arg(long)]
    mic: bool,
    /// Emit live session, draft, committed and completion events as JSON Lines
    #[arg(long, conflicts_with = "json")]
    pub(crate) jsonl: bool,
    /// Include timing. Batch segments use seconds; live JSON turns and words use milliseconds
    #[arg(long)]
    timestamps: bool,
    /// Language hint, for example en or zh
    #[arg(long)]
    language: Option<String>,
    /// Engine ID from fa asr models (batch default: transcribe-2-pro, live default: transcribe-stream-2)
    #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(crate::engines::ASR_MODELS))]
    model: Option<String>,
    /// Turn detection mode for live ASR (auto, vad or manual; default: auto)
    #[arg(long, value_parser = ["auto", "vad", "manual"])]
    turn_mode: Option<String>,
    /// Silence timeout in milliseconds (auto: 3000–60000; vad/manual: 300–60000)
    #[arg(long)]
    silence_timeout_ms: Option<u32>,
    /// Emit eager turn commits in live auto turn-detection mode
    #[arg(long)]
    eager: bool,
    /// Focus on the primary speaker in live ASR (transcribe-stream-2)
    #[arg(long, action = clap::ArgAction::Set)]
    primary_speaker: Option<bool>,
    /// Stream a recording at 8x speed instead of 1x real-time (--live FILE only)
    #[arg(long, conflicts_with = "mic")]
    fast: bool,
    #[command(flatten)]
    pro: ProOptions,
    /// Use FISH_API_KEY with stt:write
    #[arg(long)]
    use_api_key: bool,
}

#[derive(Default, PartialEq, clap::Args)]
struct ProOptions {
    /// Speaker labels (batch Pro: auto, true or false; live transcribe-stream-2: true or false); add --timestamps for speaker_turns
    #[arg(long, value_parser = ["auto","true","false"])]
    diarize: Option<String>,
    /// Live Stream 2 only. Requires --diarize true. Pro adds $0.06 per hour, billed by the second until the session ends
    #[arg(long, value_parser = ["standard", "pro"])]
    diarization_mode: Option<String>,
    /// Keep emotion and vocal event tags (batch Pro and live transcribe-stream-2)
    #[arg(long, action = clap::ArgAction::Set)]
    tag_audio_events: Option<bool>,
    /// Exact speaker count (batch Pro)
    #[arg(long, conflicts_with_all=["min_speakers","max_speakers"], value_parser=clap::value_parser!(u32).range(1..))]
    num_speakers: Option<u32>,
    /// Minimum expected speakers (batch Pro)
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    min_speakers: Option<u32>,
    /// Maximum expected speakers (batch Pro)
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    max_speakers: Option<u32>,
    /// Render numbers as spoken words or written digits (transcribe-2-pro and live transcribe-stream-2)
    #[arg(long, value_parser=["spoken","written"])]
    text_format: Option<String>,
    /// Keep fillers and false starts (true or false; transcribe-2-pro and live transcribe-stream-2, default: true)
    #[arg(long, action = clap::ArgAction::Set)]
    verbatim: Option<bool>,
    /// Hint the spelling of a term; repeat for more terms (transcribe-2-pro and live transcribe-stream-2)
    #[arg(long = "keyterm", visible_alias = "keyterms")]
    keyterms: Vec<String>,
}
impl ProOptions {
    fn validate_batch(&self, model: &str) -> Result<()> {
        if self == &Self::default() {
            return Ok(());
        }
        if self.diarization_mode.is_some() {
            return Err(media::invalid(
                "--diarization-mode requires --live or --mic with transcribe-stream-2.",
            ));
        }
        // The API serves the retired file alias with 2 Pro. Preserve the caller's header.
        let model = match model {
            "transcribe-1" => "transcribe-2-pro",
            other => other,
        };
        if !matches!(model, "transcribe-1-pro" | "transcribe-2-pro") {
            return Err(media::invalid(
                "Select --model transcribe-2-pro for batch Pro options.",
            ));
        }
        if model != "transcribe-2-pro"
            && (self.text_format.is_some() || self.verbatim.is_some() || !self.keyterms.is_empty())
        {
            return Err(media::invalid(
                "--text-format, --verbatim and --keyterm require transcribe-2-pro.",
            ));
        }
        if self.diarize.as_deref() == Some("false")
            && [self.num_speakers, self.min_speakers, self.max_speakers]
                .iter()
                .any(Option::is_some)
        {
            return Err(media::invalid("Speaker counts require diarization."));
        }
        if self
            .min_speakers
            .zip(self.max_speakers)
            .is_some_and(|(lo, hi)| lo > hi)
        {
            return Err(media::invalid("--min-speakers exceeds --max-speakers."));
        }
        if self.keyterms.len() > 128
            || self.keyterms.iter().any(|t| {
                t.trim().is_empty()
                    || t.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .count()
                        > 50
                    || t.split_whitespace().count() > 8
            })
        {
            return Err(media::invalid(
                "Use up to 128 nonempty key terms, each up to 50 characters and 8 words.",
            ));
        }
        Ok(())
    }

    fn validate_live(&self, model: &str) -> Result<()> {
        if self == &Self::default() {
            return Ok(());
        }
        if self.num_speakers.is_some() || self.min_speakers.is_some() || self.max_speakers.is_some()
        {
            return Err(media::invalid(
                "--num-speakers, --min-speakers and --max-speakers are batch-only options.",
            ));
        }
        if model != "transcribe-stream-2" {
            return Err(media::invalid(
                "Live --diarize, --diarization-mode, --tag-audio-events, --text-format, --verbatim and --keyterm require transcribe-stream-2.",
            ));
        }
        if self.diarize.as_deref() == Some("auto") {
            return Err(media::invalid("Live --diarize accepts true or false."));
        }
        if self.diarization_mode.is_some() && self.diarize.as_deref() != Some("true") {
            return Err(media::invalid(
                "--diarization-mode requires --diarize true.",
            ));
        }
        if self.keyterms.len() > 100
            || self
                .keyterms
                .iter()
                .any(|t| t.trim().is_empty() || t.trim().chars().count() > 32)
        {
            return Err(media::invalid(
                "Use up to 100 nonempty key terms, each up to 32 characters, for live ASR.",
            ));
        }
        Ok(())
    }
    fn add_to(self, mut form: Form) -> Form {
        for (name, value) in [
            ("diarize", self.diarize),
            ("text_format", self.text_format),
            ("verbatim", self.verbatim.map(|v| v.to_string())),
            (
                "tag_audio_events",
                self.tag_audio_events.map(|v| v.to_string()),
            ),
            ("num_speakers", self.num_speakers.map(|v| v.to_string())),
            ("min_speakers", self.min_speakers.map(|v| v.to_string())),
            ("max_speakers", self.max_speakers.map(|v| v.to_string())),
        ] {
            if let Some(v) = value {
                form = form.text(name, v);
            }
        }
        for term in self.keyterms {
            form = form.text("keyterms", term);
        }
        form
    }
}

#[derive(Deserialize, Serialize)]
struct Segment {
    start: f64,
    end: f64,
    text: String,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}
#[derive(Deserialize, Serialize)]
struct Transcript {
    text: String,
    duration: f64,
    #[serde(default)]
    segments: Vec<Segment>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

pub(crate) fn execute(mut args: Args, json_mode: bool) -> Result<Option<Output>> {
    if let Some(action) = args.action.take() {
        return action.execute().map(Some);
    }
    if args
        .language
        .as_ref()
        .is_some_and(|lang| lang.trim().is_empty())
    {
        return Err(media::invalid("Supply a nonempty language hint."));
    }
    let live = args.live || args.mic;
    if args
        .model
        .as_ref()
        .is_some_and(|m| m.starts_with("transcribe-stream-") != live)
    {
        return Err(media::invalid(
            "Choose a live model with --live or --mic, or a batch model for a recording.",
        ));
    }
    if live {
        let model = args
            .model
            .as_deref()
            .unwrap_or(crate::engines::DEFAULT_LIVE_ASR);
        if model == "transcribe-stream-1" && args.language.is_some() {
            return Err(media::invalid(
                "Live language hints require transcribe-stream-2.",
            ));
        }
        if args.primary_speaker.is_some() && model != "transcribe-stream-2" {
            return Err(media::invalid(
                "--primary-speaker requires transcribe-stream-2.",
            ));
        }
        let mode = args.turn_mode.as_deref().unwrap_or("auto");
        if args.eager && mode != "auto" {
            return Err(media::invalid("--eager requires --turn-mode auto."));
        }
        if let Some(ms) = args.silence_timeout_ms {
            let range = if mode == "auto" {
                3000..=60000
            } else {
                300..=60000
            };
            if !range.contains(&ms) {
                return Err(media::invalid(if mode == "auto" {
                    "Use --silence-timeout-ms between 3000 and 60000 for auto turn mode."
                } else {
                    "Use --silence-timeout-ms between 300 and 60000 for vad/manual turn mode."
                }));
            }
        }
        args.pro.validate_live(model)?;
        return realtime::execute(args, json_mode);
    }
    if args.turn_mode.is_some()
        || args.silence_timeout_ms.is_some()
        || args.eager
        || args.primary_speaker.is_some()
        || args.fast
    {
        return Err(media::invalid(
            "--turn-mode, --silence-timeout-ms, --eager, --primary-speaker and --fast require --live or --mic.",
        ));
    }
    args.pro
        .validate_batch(args.model.as_deref().unwrap_or(crate::engines::DEFAULT_ASR))?;
    if args.jsonl {
        return Err(media::invalid("Use --jsonl with --live or --mic."));
    }
    let client = auth::http()?;
    transcribe(args, &client, auth::ISSUER, json_mode, auth::business_key).map(Some)
}

fn transcribe(
    args: Args,
    client: &Client,
    issuer: &str,
    json_mode: bool,
    credential: impl FnOnce(bool, &str) -> Result<String>,
) -> Result<Output> {
    let (audio, _) = media::upload(args.input.as_deref().context("Missing recording.")?, false)?;
    let mut form = Form::new()
        .part("audio", audio)
        .text("ignore_timestamps", (!args.timestamps).to_string());
    if let Some(lang) = args.language {
        form = form.text("language", lang);
    }
    let _loading = terminal::loading("Transcribing audio", json_mode);
    let key = credential(args.use_api_key, "stt:write")?;
    let result: Transcript = auth::send_once_with_timeout(
        client
            .post(format!("{issuer}/v1/asr"))
            .header(
                "model",
                args.model.as_deref().unwrap_or(crate::engines::DEFAULT_ASR),
            )
            .header("Accept", "application/json")
            .bearer_auth(key)
            .multipart(args.pro.add_to(form)),
        "Transcribe audio",
        "A repeat request can incur another charge.",
        std::time::Duration::from_secs(900),
    )?
    .json()
    .context("Invalid or interrupted transcript. A repeat request can incur another charge.")?;
    ensure!(
        result.duration.is_finite() && result.duration >= 0.0,
        "Invalid audio duration in ASR response."
    );
    for segment in &result.segments {
        ensure!(
            segment.start >= 0.0 && segment.end >= segment.start,
            "Invalid ASR segment bounds."
        );
    }
    let human = if args.timestamps && !result.segments.is_empty() {
        result
            .segments
            .iter()
            .map(|s| {
                format!(
                    "{:.3}–{:.3} s  {}",
                    s.start,
                    s.end,
                    terminal::one_line(&s.text)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        terminal::one_line(&result.text)
    };
    Ok(Output::new(json!(result), human))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};
    use tiny_http::{Response, Server};

    #[test]
    fn batch_pro_forwards_repeated_terms_and_preserves_extended_results() {
        for model in ["transcribe-2-pro", "transcribe-1"] {
            check_batch_pro_request(model);
        }
    }

    fn check_batch_pro_request(model: &'static str) {
        let opts = ProOptions {
            diarize: Some("true".into()),
            num_speakers: Some(1),
            text_format: Some("written".into()),
            verbatim: Some(false),
            tag_audio_events: Some(true),
            keyterms: vec!["Fish Audio".into(), "Rust".into()],
            ..Default::default()
        };
        opts.validate_batch(model).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut request = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert!(
                request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("model") && h.value.as_str() == model)
            );
            let mut bytes = Vec::new();
            request.as_reader().read_to_end(&mut bytes).unwrap();
            let body = String::from_utf8_lossy(&bytes);
            for (field, value) in [
                ("diarize", "true"),
                ("num_speakers", "1"),
                ("text_format", "written"),
                ("verbatim", "false"),
                ("tag_audio_events", "true"),
                ("keyterms", "Fish Audio"),
                ("keyterms", "Rust"),
            ] {
                assert!(body.contains(&format!("name=\"{field}\"\r\n\r\n{value}")));
            }
            request.respond(Response::from_string(r#"{"text":"demo","duration":0.4,"segments":[{"text":"demo","start":0,"end":0.4,"speaker":"S1"}],"speaker_turns":[{"speaker":"S1"}],"request_id":"fixture"}"#)).unwrap();
        });
        let args = Args {
            action: None,
            pro: opts,
            input: Some("tests/fixtures/tone.mp3".into()),
            live: false,
            mic: false,
            jsonl: false,
            timestamps: true,
            language: None,
            model: Some(model.into()),
            turn_mode: None,
            silence_timeout_ms: None,
            eager: false,
            primary_speaker: None,
            fast: false,
            use_api_key: true,
        };
        let out = transcribe(
            args,
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            true,
            |_, _| Ok("fixture".into()),
        )
        .unwrap();
        worker.join().unwrap();
        assert_eq!(out.data["speaker_turns"][0]["speaker"], "S1");
        assert_eq!(out.data["segments"][0]["speaker"], "S1");
        assert_eq!(out.data["request_id"], "fixture");
    }

    #[test]
    fn uses_the_transcription_scope_and_preserves_word_times() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut r = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/v1/asr");
            for (name, value) in [
                ("model", "transcribe-1"),
                ("Authorization", "Bearer fixture"),
            ] {
                assert!(
                    r.headers().iter().any(|h| h
                        .field
                        .as_str()
                        .as_str()
                        .eq_ignore_ascii_case(name)
                        && h.value.as_str() == value)
                );
            }
            let mut bytes = Vec::new();
            r.as_reader().read_to_end(&mut bytes).unwrap();
            let body = String::from_utf8_lossy(&bytes);
            for text in [
                "name=\"audio\"",
                "name=\"ignore_timestamps\"\r\n\r\nfalse",
                "name=\"language\"\r\n\r\nen",
            ] {
                assert!(body.contains(text));
            }
            r.respond(Response::from_string(r#"{"text":"hello","duration":1.0,"segments":[{"text":"hello","start":0.1,"end":0.8}],"language_code":"en"}"#)).unwrap();
        });
        let args = Args {
            action: None,
            pro: ProOptions::default(),
            input: Some(PathBuf::from("tests/fixtures/tone.mp3")),
            live: false,
            mic: false,
            jsonl: false,
            timestamps: true,
            language: Some("en".into()),
            model: Some("transcribe-1".into()),
            turn_mode: None,
            silence_timeout_ms: None,
            eager: false,
            primary_speaker: None,
            fast: false,
            use_api_key: false,
        };
        let out = transcribe(
            args,
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            true,
            |key, path| {
                assert!(!key);
                assert_eq!(path, "stt:write");
                Ok("fixture".into())
            },
        )
        .unwrap();
        assert_eq!(out.data["segments"][0]["end"], 0.8);
        assert_eq!(out.human, "0.100–0.800 s  hello");
        worker.join().unwrap();
    }

    #[test]
    fn batch_uploads_streamed_wav_with_metadata_unchanged() {
        use crate::media::test_wav::tagged;
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("api.wav");
        std::fs::write(&input, tagged(true)).unwrap();
        let crate::Command::Asr(args) =
            crate::Cli::try_parse_from(["fa", "asr", input.to_str().unwrap()])
                .unwrap()
                .command
        else {
            unreachable!()
        };
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), "/v1/asr");
            let mut body = Vec::new();
            req.as_reader().read_to_end(&mut body).unwrap();
            let expected = tagged(true);
            assert!(body.windows(expected.len()).any(|w| w == expected));
            req.respond(Response::from_string(
                r#"{"text":"ok","duration":1.0,"segments":[]}"#,
            ))
            .unwrap();
        });
        let out = transcribe(
            args,
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            true,
            |_, _| Ok("fixture".into()),
        )
        .unwrap();
        assert_eq!(out.data["text"], "ok");
        assert_eq!(std::fs::read(input).unwrap(), tagged(true));
        worker.join().unwrap();
    }

    #[test]
    fn batch_defaults_to_transcribe_2_pro_when_model_is_omitted() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let r = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert!(
                r.headers()
                    .iter()
                    .any(|h| h.field.equiv("model") && h.value.as_str() == "transcribe-2-pro")
            );
            r.respond(Response::from_string(
                r#"{"text":"ok","duration":0.5,"segments":[]}"#,
            ))
            .unwrap();
        });
        let args = Args {
            action: None,
            pro: ProOptions::default(),
            input: Some(PathBuf::from("tests/fixtures/tone.mp3")),
            live: false,
            mic: false,
            jsonl: false,
            timestamps: false,
            language: None,
            model: None,
            turn_mode: None,
            silence_timeout_ms: None,
            eager: false,
            primary_speaker: None,
            fast: false,
            use_api_key: true,
        };
        let out = transcribe(
            args,
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            true,
            |_, _| Ok("fixture".into()),
        )
        .unwrap();
        assert_eq!(out.data["text"], "ok");
        worker.join().unwrap();
    }

    #[test]
    fn batch_alias_keeps_validation_and_does_not_promote_other_models() {
        let common = ProOptions {
            diarize: Some("false".into()),
            ..Default::default()
        };
        common.validate_batch("transcribe-1-pro").unwrap();
        assert!(common.validate_batch("unknown").is_err());
        let conflicting = ProOptions {
            num_speakers: Some(2),
            ..common
        };
        assert!(conflicting.validate_batch("transcribe-1").is_err());
        let keyterm = ProOptions {
            keyterms: vec!["Fish".into()],
            ..Default::default()
        };
        for model in ["transcribe-1-pro", "Transcribe-1", "unknown"] {
            assert!(keyterm.validate_batch(model).is_err());
        }
    }

    #[test]
    fn live_verbatim_and_diarization_mode_validate_models_and_conflicts() {
        for verbatim in [true, false] {
            let opts = ProOptions {
                verbatim: Some(verbatim),
                ..Default::default()
            };
            assert!(opts.validate_batch("transcribe-2-pro").is_ok());
            assert!(opts.validate_batch("transcribe-1-pro").is_err());
            opts.validate_batch("transcribe-1").unwrap();
            assert!(opts.validate_live("transcribe-stream-2").is_ok());
            assert!(opts.validate_live("transcribe-stream-1").is_err());
        }
        for mode in ["standard", "pro"] {
            for diarize in [None, Some("false"), Some("auto"), Some("true")] {
                let opts = ProOptions {
                    diarize: diarize.map(str::to_owned),
                    diarization_mode: Some(mode.into()),
                    ..Default::default()
                };
                assert_eq!(
                    opts.validate_live("transcribe-stream-2").is_ok(),
                    diarize == Some("true")
                );
                assert!(opts.validate_live("transcribe-stream-1").is_err());
                assert!(opts.validate_batch("transcribe-2-pro").is_err());
            }
        }
    }
}
