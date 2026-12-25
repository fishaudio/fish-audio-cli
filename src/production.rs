mod audio;
pub(crate) mod encoded;
use crate::engines::{Task, TtsAction};
mod options;
use options::{Options, Payload};
mod playback;
use crate::terminal::preview;
mod timed;

use crate::{Output, auth, failure};
use anyhow::{Context, Result};
use audio::AudioOutput;
pub(crate) use audio::Interrupt;
use clap::Args;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Args)]
#[command(
    args_conflicts_with_subcommands = true,
    after_long_help = "Examples:
  fa tts models                      List current TTS engine IDs
  fa tts -- models                   Speak the literal word models
  fa tts \"Hello, world.\" --timestamps
  fa tts --file script.txt --timestamps -o speech.mp3 --json > timing.json
  fa tts --live --stdin
  fa tts --websocket --stdin -o live.mp3 --json
  fa tts \"Hello\" --format wav --sample-rate 16000 -o speech.wav --json
  fa play speech.wav                 Replay the saved file offline
  fa tts \"Another line\" --reference-audio voice.wav --reference-text \"Original line\" -o new.mp3

By default fa tts plays speech as it arrives. Use -o FILE to save; add --play for listening. For CI use --use-api-key (FISH_API_KEY); --json prints a receipt, -o - writes audio. Ctrl-C cancels with exit 130. MP3, WAV and PCM stream natively on macOS and Windows; Opus playback uses ffplay.
For live input, press Return after each line. End input with Ctrl-D (Windows: Ctrl-Z then Return).
JSON receipts show the requested voice_id, voice_source, speed and other explicit settings. Null means unspecified. References and scripts are not copied into the settings. If synthesis is unconfirmed, check team usage before retrying, even when the server returns Retry-After.
For timestamped modes read timing.segments in seconds from the start. MP3 stdout streams immediately; other stdout formats are validated before emission. A named output becomes visible only after success."
)]
pub(crate) struct Tts {
    #[command(subcommand)]
    action: Option<TtsAction>,
    #[command(flatten)]
    options: Options,
    /// Text to synthesize
    #[arg(conflicts_with_all = ["file", "stdin"])]
    text: Option<String>,
    /// Read UTF-8 text from a file
    #[arg(long, value_name = "PATH", conflicts_with = "stdin")]
    file: Option<PathBuf>,
    /// Read UTF-8 text from standard input (also the default with piped input)
    #[arg(long)]
    stdin: bool,
    /// Request word timings over SSE. Use --json for absolute segment times in seconds
    #[arg(long)]
    timestamps: bool,
    /// Stream UTF-8 input over WebSocket and return word timings. A newline flushes buffered text
    #[arg(long)]
    live: bool,
    /// Speech synthesis engine ID from fa models (or fa tts models)
    #[arg(long, default_value = crate::engines::DEFAULT_TTS, value_parser = clap::builder::PossibleValuesParser::new(crate::engines::TTS_MODELS))]
    model: String,
    /// Latency-quality trade-off for synthesis
    #[arg(long, default_value = "balanced", value_parser = ["balanced", "low", "normal"])]
    latency: String,
    /// Speaker ID from fa voice list (omit to use the service default)
    #[arg(long)]
    voice: Option<String>,
    /// Apply a published dictionary version (repeat up to three times, in order)
    #[arg(long = "dictionary", value_name = "DICTIONARY_ID:VERSION_ID")]
    dictionaries: Vec<crate::dictionary::DictionaryRef>,
    /// Save a new audio file, or use - for audio on stdout; omit to play a preview
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// Also play the audio when saving with -o
    #[arg(long)]
    play: bool,
    /// Save verbatim SRT subtitles (implies --timestamps unless --live is set)
    #[arg(long, value_name = "PATH", conflicts_with = "websocket")]
    srt: Option<PathBuf>,
    /// Save verbatim WebVTT subtitles (implies --timestamps unless --live is set)
    #[arg(long, value_name = "PATH", conflicts_with = "websocket")]
    vtt: Option<PathBuf>,
    /// Use the team's FISH_API_KEY for this request
    #[arg(long)]
    use_api_key: bool,
}

pub(crate) fn api_key() -> Result<String> {
    std::env::var("FISH_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| failure("api_key_required", 3, "Set FISH_API_KEY to a team API key."))
}

enum Credential {
    OAuth(String),
    ApiKey(String, Option<String>),
}

impl Credential {
    fn load(
        client: &Client,
        use_api_key: bool,
        required: &str,
        legacy: Option<&str>,
    ) -> Result<Self> {
        if use_api_key {
            api_key().map(|k| Self::ApiKey(k, None))
        } else if let Some((key, team_id)) = auth::wallet_key()? {
            Ok(Self::ApiKey(key, team_id))
        } else {
            auth::access(client, required, legacy).map(Self::OAuth)
        }
    }
}

#[derive(Deserialize)]
struct Balance {
    team_id: String,
    available_credit: String,
    currency: String,
}
#[derive(Deserialize, serde::Serialize)]
pub(crate) struct KeyInfo {
    pub(crate) team_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) team_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agent_workspace_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    key_type: String,
    pub(crate) effective_scopes: Vec<String>,
}

pub(crate) fn fetch_key_info(
    client: &Client,
    issuer: &str,
    key: &str,
    agent_context: bool,
) -> Result<KeyInfo> {
    let mut req = client
        .get(format!("{}/apikey/self", issuer.trim_end_matches('/')))
        .bearer_auth(key);
    if agent_context {
        req = req.query(&[("include_agent_context", true)]);
    }
    auth::checked(req.send(), "API key lookup")?
        .json()
        .context("Invalid API key response")
}

pub(crate) fn key_info(device: bool) -> Result<Output> {
    let bearer = if device {
        auth::device_key("")?
    } else {
        api_key()?
    };
    let key = fetch_key_info(&auth::http()?, auth::ISSUER, &bearer, true)?;
    Ok(Output::new(
        json!(&key),
        format!(
            "Team: {}{}{}\nKey type: {}\nPermissions: {}",
            key.team_id,
            key.team_name
                .as_deref()
                .map(|s| format!(" ({})", crate::terminal::one_line(s)))
                .unwrap_or_default(),
            key.agent_workspace_id
                .as_deref()
                .map(|s| format!("\nAgent workspace: {}", crate::terminal::one_line(s)))
                .unwrap_or_default(),
            key.key_type,
            key.effective_scopes.join(", ")
        ),
    ))
}

fn fetch_balance(client: &Client, issuer: &str, credential: &Credential) -> Result<Balance> {
    match credential {
        Credential::OAuth(token) => auth::checked(
            client
                .get(format!("{issuer}/oauth/cli/balance"))
                .bearer_auth(token)
                .send(),
            "Balance lookup",
        )?
        .json()
        .context("Invalid balance response"),
        Credential::ApiKey(key, known_team) => {
            #[derive(Deserialize)]
            struct Wallet {
                available_credit: String,
            }
            let team_id = match known_team {
                Some(id) => id.clone(),
                None => fetch_key_info(client, issuer, key, false)?.team_id,
            };
            let wallet: Wallet = auth::checked(
                client
                    .get(format!("{issuer}/wallet/self/api-credit"))
                    .query(&[("team_id", &team_id)])
                    .bearer_auth(key)
                    .send(),
                "Balance lookup",
            )?
            .json()
            .context("Invalid balance response")?;
            Ok(Balance {
                team_id,
                available_credit: wallet.available_credit,
                currency: "USD".into(),
            })
        }
    }
}

pub(crate) fn balance(use_api_key: bool) -> Result<Output> {
    let client = auth::http()?;
    let credential =
        Credential::load(&client, use_api_key, auth::READ, Some(auth::LEGACY_BALANCE))?;
    let b = fetch_balance(&client, auth::ISSUER, &credential)?;
    Ok(Output::new(
        json!({"team_id":b.team_id,"available_credit":b.available_credit,"currency":b.currency}),
        format!(
            "Available API credit: {} {}\nTeam: {}",
            b.available_credit, b.currency, b.team_id
        ),
    ))
}

impl Tts {
    pub(crate) fn raw_stdout(&self) -> bool {
        self.output.as_deref() == Some(Path::new("-"))
    }

    fn resolve_input(&mut self, show_prompts: bool) -> Result<Option<timed::Input>> {
        if matches!(self.model.as_str(), "s3-pro-free" | "s2.1-pro-free") {
            self.options.check_free_prosody()?;
            if self.latency == "low" {
                return Err(failure(
                    "invalid_input",
                    2,
                    "The free tier does not support low latency. Choose balanced or normal, or use a paid model.",
                ));
            }
        }
        if self.dictionaries.len() > 3 {
            return Err(failure(
                "invalid_input",
                2,
                "Use at most three dictionary versions.",
            ));
        }
        if self.voice.as_ref().is_some_and(|v| v.trim().is_empty()) {
            return Err(failure("invalid_input", 2, "Provide a nonempty voice ID."));
        }
        if let Some(voice) = &self.voice {
            let id = voice.strip_prefix("fish-audio/").unwrap_or(voice);
            if crate::engines::TTS_MODELS.contains(&id) || crate::engines::ASR_MODELS.contains(&id)
            {
                return Err(failure(
                    "invalid_input",
                    2,
                    "Use --model for a speech engine. For --voice, choose a speaker ID from 'fa voice list'.",
                ));
            }
        }
        if self.live || self.options.websocket {
            return timed::Input::open(self, show_prompts).map(Some);
        }
        let text = if let Some(text) = self.text.take() {
            text
        } else if let Some(path) = &self.file {
            std::fs::read_to_string(path)
                .map_err(|_| failure("invalid_input", 2, "Cannot read input file as UTF-8 text."))?
        } else if self.stdin || !io::stdin().is_terminal() {
            let mut text = String::new();
            io::stdin().read_to_string(&mut text).map_err(|_| {
                failure(
                    "invalid_input",
                    2,
                    "Cannot read standard input as UTF-8 text.",
                )
            })?;
            text
        } else {
            return Err(failure(
                "invalid_input",
                2,
                "Provide text, --file PATH, or piped standard input.",
            ));
        };
        if text.trim().is_empty() {
            return Err(failure(
                "invalid_input",
                2,
                "Provide nonempty text and a nonempty voice ID if specified.",
            ));
        }
        self.text = Some(text);
        Ok(None)
    }
}

#[derive(Debug)]
struct Synthesis {
    stream: audio::Stats,
    ticket_ms: Option<u64>,
    response_headers_ms: u64,
    receipt_rendered: bool,
    timing: Option<timed::Report>,
}

// Receiving a rate limit or losing the response does not make a paid POST safe to replay.
// Keep known headers, but never copy the upstream response body into this diagnostic.
fn synthesis_error(mut err: anyhow::Error) -> anyhow::Error {
    if let Some(f) = err.downcast_mut::<crate::Failure>()
        && (f.1 == 5 || f.3 == Some(408))
    {
        f.0 = "synthesis_unconfirmed";
        f.1 = 1;
        f.2 = match f.3 {
            Some(429) => "Synthesis rate limited (HTTP 429). ".into(),
            Some(status) => format!("Synthesis failed (HTTP {status}). "),
            None => String::new(),
        };
        f.2.push_str("The synthesis result is unknown. Check team usage before trying again.");
        if let Some(delay) = &f.6.retry_after {
            f.2.push_str(&format!(" Retry-After: {delay}."));
        }
        if let Some(id) = &f.4 {
            f.2.push_str(&format!(" Request ID {id}."));
        }
    }
    err
}

fn generate(
    client: &Client,
    issuer: &str,
    bearer: &str,
    args: &Tts,
    input: Option<timed::Input>,
    mut output: AudioOutput,
) -> Result<Synthesis> {
    let mut payload = json!({"text":args.text,"format":"mp3","latency":args.latency});
    if input.is_some() {
        payload["text"] = json!("");
    }
    if let Some(voice) = &args.voice {
        payload["reference_id"] = json!(voice);
    }
    if !args.dictionaries.is_empty() {
        payload["pronunciation_dictionary"] = json!(args.dictionaries);
    }
    let payload = args.options.payload(payload)?;
    let ticket_ms = None;
    output.phase(preview::Phase::Request);
    let started = Instant::now();
    let (stream, response_headers_ms, timing) = if args.timestamps || input.is_some() {
        let (stream, headers, timing) = timed::stream(
            client,
            issuer,
            bearer.to_owned(),
            timed::Request {
                model: args.model.clone(),
                payload,
                live_input: input,
            },
            &mut output,
            started,
        )?;
        (stream, headers, timing)
    } else {
        let response = auth::checked(
            payload
                .attach(
                    client
                        .post(format!("{issuer}/v1/tts"))
                        .bearer_auth(bearer)
                        .header("model", &args.model),
                )?
                .timeout(Duration::from_secs(300))
                .send(),
            "Synthesis",
        )
        .map_err(synthesis_error)?;
        let response_headers_ms = started.elapsed().as_millis() as u64;
        output.phase(preview::Phase::Reading);
        (
            audio::stream(response, &mut output, started)?,
            response_headers_ms,
            None,
        )
    };
    let panel = output.preview.take();
    output.finish(args.output.as_deref())?;
    let receipt_rendered =
        stream.ttfa_ms.is_some() && panel.is_some_and(preview::Preview::complete);
    Ok(Synthesis {
        stream,
        ticket_ms,
        response_headers_ms,
        receipt_rendered,
        timing,
    })
}

fn check_subtitle_output(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(_) => Err(failure(
            "output_exists",
            2,
            &format!(
                "Subtitle output {} already exists. Choose a new filename.",
                path.display()
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn write_subtitle(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("Cannot create subtitle file {}", path.display()))?;
    temp.write_all(content.as_bytes())?;
    temp.flush()?;
    crate::persist_output(temp, path, false)
        .with_context(|| format!("Cannot save subtitle file {}", path.display()))?;
    Ok(())
}

pub(crate) fn tts(mut args: Tts, json_output: bool) -> Result<Option<Output>> {
    if let Some(TtsAction::Models(list)) = args.action.take() {
        return list.execute(Task::Tts).map(Some);
    }

    let raw = args.raw_stdout();
    if raw && json_output {
        return Err(failure(
            "output_conflict",
            2,
            "Choose raw audio (-o -) or JSON output.",
        ));
    }
    if let Some(srt) = &args.srt {
        check_subtitle_output(srt)?;
    }
    if let Some(vtt) = &args.vtt {
        check_subtitle_output(vtt)?;
    }
    if let (Some(srt), Some(vtt)) = (&args.srt, &args.vtt)
        && srt == vtt
    {
        return Err(failure(
            "invalid_input",
            2,
            "Choose different paths for --srt and --vtt.",
        ));
    }
    if (args.srt.is_some() || args.vtt.is_some()) && !args.live {
        args.timestamps = true;
    }
    let typing = (args.live || args.options.websocket)
        && args.text.is_none()
        && args.file.is_none()
        && io::stdin().is_terminal();
    let input = args.resolve_input(!json_output && !raw)?;
    let interrupt = Interrupt::install()?;
    let interactive = !typing && !json_output && !raw && io::stderr().is_terminal();
    let output = AudioOutput::prepare(&args, interrupt, interactive, playback::open)?;
    let client = auth::http()?;
    let credential = auth::business_key(args.use_api_key, "tts:write")?;
    let synthesis = match generate(&client, auth::ISSUER, &credential, &args, input, output) {
        Err(e) if e.is::<audio::PipeClosed>() || e.is::<timed::EmptyInteractiveSession>() => {
            return Ok(None);
        }
        other => other?,
    };
    if let Some(timing) = &synthesis.timing {
        if let Some(srt) = &args.srt {
            write_subtitle(srt, &timing.to_srt())?;
        }
        if let Some(vtt) = &args.vtt {
            write_subtitle(vtt, &timing.to_vtt())?;
        }
    }
    if raw {
        if let Some(timing) = &synthesis.timing {
            eprintln!("{}", timing.display());
        }
        return Ok(None);
    }
    let stats = &synthesis.stream;
    let bytes = stats.bytes;
    let size = crate::terminal::file_size(bytes);
    let played = args.play || args.output.is_none();
    let message = match &args.output {
        Some(path) => format!("Saved {} ({size})", path.display()),
        None => format!("Played preview ({size})"),
    };
    let panel_visible = synthesis.receipt_rendered && io::stdout().is_terminal();
    if panel_visible
        && args.output.is_none()
        && synthesis.timing.is_none()
        && args.srt.is_none()
        && args.vtt.is_none()
    {
        return Ok(None);
    }
    let mut message = message;
    if !panel_visible {
        message.push_str(&format!(" · {} · {}", args.model, args.latency));
        if let Some(ms) = stats.ttfa_ms {
            message.push_str(&format!(" · TTFA {ms} ms"));
        }
    }
    let mut data = json!({
        "file":args.output, "bytes":bytes, "duration_seconds":stats.duration_seconds, "format":args.options.format.name(),
        "transport":if args.options.websocket {"websocket"} else if args.live {"websocket_with_timestamps"} else if args.timestamps {"sse"} else {"http"}, "model":args.model, "latency":args.latency, "played":played,
        "ticket_ms":synthesis.ticket_ms, "response_headers_ms":synthesis.response_headers_ms,
        "setup_ms":stats.setup_ms, "ttfa_ms":stats.ttfa_ms, "first_byte_ms":stats.first_byte_ms,
        "first_frame_ms":if args.options.format==options::Format::Mp3 {Some(stats.first_frame_ms)} else {None}, "receive_ms":stats.receive_ms
    });
    args.options
        .add_receipt_settings(&mut data, args.voice.as_deref());
    if let Some(srt) = &args.srt {
        data["srt"] = json!(srt);
        message.push_str(&format!("\nSaved SRT: {}", srt.display()));
    }
    if let Some(vtt) = &args.vtt {
        data["vtt"] = json!(vtt);
        message.push_str(&format!("\nSaved VTT: {}", vtt.display()));
    }
    if let Some(timing) = synthesis.timing {
        if panel_visible {
            message = timing.display();
        } else {
            message.push('\n');
            message.push_str(&timing.display());
        }
        data["timing"] = serde_json::to_value(timing)?;
    }
    Ok(Some(Output::new(data, message)))
}

#[cfg(test)]
mod tests;
