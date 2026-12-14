use crate::{Output, asr::RecordingSource, auth, failure, media, socket};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use reqwest_websocket::{Message, WebSocket};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    io::{self, BufRead, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::{
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Exchange caller audio, turn events and your application's reply text over one WebSocket
    Converse(Converse),
}

#[derive(clap::Args)]
#[command(
    after_long_help = "One short session (team API credit; no LLM required):
  fa duplex converse --say 'Hello from Fish Audio.' -o reply.wav --json

Drive a conversation from an application:
  fa duplex converse --use-api-key --jsonl --sample-rate 16000
Send one JSON object per stdin line. The CLI starts the session and supplies silence between caller frames. Send 20–100 ms of mono signed 16-bit LE caller audio in real time:
  {\"type\":\"audio\",\"data\":\"BASE64_PCM\"}
Alternatively pass --input caller.wav to replay caller audio. Read turn.committed on stdout, then send your own reply:
  {\"type\":\"reply.text\",\"reply_id\":\"r1\",\"text\":\"How can I help?\",\"last\":true}
  {\"type\":\"reply.cancel\",\"reply_id\":\"r1\"}
With --jsonl, audio.data is base64 PCM unless -o captures it. On reply.interrupted discard queued playback; use reply.done.heard_text for history. Read and write concurrently. Close stdin after the last turn to drain submitted replies. Ctrl-C cancels. The final session.finished event and exit 0 indicate a clean local close. API keys need realtime:write."
)]
pub struct Converse {
    /// Use FISH_API_KEY (Classic or scoped with realtime:write)
    #[arg(long)]
    use_api_key: bool,
    /// Speak one supplied reply and finish after its receipt (no stdin required)
    #[arg(long, value_name = "TEXT")]
    say: Option<String>,
    /// Stream the audio from a recording as caller input at its native rate
    #[arg(long, conflicts_with = "sample_rate", value_name = "FILE")]
    input: Option<PathBuf>,
    /// Input PCM rate in Hz (default 16000); output is negotiated during startup
    #[arg(long)]
    sample_rate: Option<u32>,
    /// Audio encoding (pcm_s16le or mulaw; mulaw requires 8000 Hz)
    #[arg(long, value_parser = ["pcm_s16le", "mulaw"])]
    encoding: Option<String>,
    /// Requested output sample rate in Hz (8000, 16000, 24000, 44100 or 48000)
    #[arg(long)]
    output_sample_rate: Option<u32>,
    /// Enable server-side noise cancellation on caller audio
    #[arg(long, action = clap::ArgAction::Set)]
    noise_cancellation: Option<bool>,
    /// Agent speaking style during overlaps (natural or quiet)
    #[arg(long, value_parser = ["natural", "quiet"])]
    own_speech: Option<String>,
    /// Backchannel responsiveness (1 to 10)
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=10))]
    backchannel_strength: Option<u8>,
    /// Subscribe to interim transcript events
    #[arg(long)]
    interim: bool,
    /// Subscribe to backchannel events
    #[arg(long)]
    backchannel_events: bool,
    /// Client playback delay hint in milliseconds (0 to 5000)
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=5000))]
    playback_delay_ms: Option<u32>,
    /// Select the agent's spoken language
    #[arg(long,value_parser=["en","zh","ja","es","pt","fr","de","ko"])]
    language: Option<String>,
    /// Voice Library reference ID
    #[arg(long)]
    voice: Option<String>,
    /// Write received audio to a new mono PCM WAV file
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
    /// Flush protocol events to stdout as JSON Lines
    #[arg(long, conflicts_with = "json")]
    pub jsonl: bool,
    /// Maximum session length in seconds
    #[arg(long,default_value_t=300,value_parser=clap::value_parser!(u64).range(1..))]
    timeout: u64,
}

fn stdin_frames() -> mpsc::Receiver<Result<Value>> {
    let (tx, rx) = mpsc::channel(4);
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = String::new();
            let result = (|| -> Result<Option<Value>> {
                let len = (&mut input).take(1024 * 1024 + 1).read_line(&mut line)?;
                if len == 0 {
                    return Ok(None);
                }
                ensure!(len <= 1024 * 1024, "Duplex input line exceeds 1 MiB");
                Ok(Some(
                    serde_json::from_str(&line)
                        .context("Expected one JSON object per input line")?,
                ))
            })();
            match result {
                Ok(Some(v)) => {
                    if tx.blocking_send(Ok(v)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    rx
}

fn pack(value: &impl Serialize) -> Result<Message> {
    Ok(Message::Binary(rmp_serde::to_vec_named(value)?.into()))
}
fn audio_frame(bytes: &[u8]) -> Result<Message> {
    #[derive(Serialize)]
    struct Audio<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        #[serde(with = "serde_bytes")]
        data: &'a [u8],
    }
    pack(&Audio {
        kind: "audio",
        data: bytes,
    })
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    data: Option<serde_bytes::ByteBuf>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}
impl Event {
    fn json(&self) -> Value {
        let mut v = Value::Object(self.fields.clone());
        v["type"] = json!(self.kind);
        v
    }
}
async fn next(ws: &mut WebSocket) -> Result<Event> {
    loop {
        match ws
            .next()
            .await
            .context("Duplex connection ended before completion")??
        {
            Message::Binary(buf) => {
                return rmp_serde::from_slice(&buf).context("Invalid Duplex MessagePack event");
            }
            Message::Close { .. } => bail!("Duplex connection closed before completion"),
            _ => continue,
        }
    }
}

fn emit(v: &Value) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, v)?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

struct Capture {
    file: NamedTempFile,
    path: PathBuf,
}
impl Capture {
    fn open(path: &Path) -> Result<Self> {
        if !path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("wav"))
            || path.exists()
        {
            return Err(media::invalid("Choose a new .wav file for Duplex output."));
        }
        let mut file = NamedTempFile::new_in(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?;
        file.write_all(&[0; 44])?;
        Ok(Self {
            file,
            path: path.into(),
        })
    }
    fn finish(mut self, rate: u32, bytes: u64) -> Result<()> {
        let len = u32::try_from(bytes).context("Recording exceeds WAV limit")?;
        let riff = len
            .checked_add(36)
            .context("Recording exceeds RIFF limit")?;
        self.file.rewind()?;
        let f = self.file.as_file_mut();
        f.write_all(b"RIFF")?;
        f.write_all(&riff.to_le_bytes())?;
        f.write_all(b"WAVEfmt ")?;
        f.write_all(&16u32.to_le_bytes())?;
        f.write_all(&1u16.to_le_bytes())?;
        f.write_all(&1u16.to_le_bytes())?;
        f.write_all(&rate.to_le_bytes())?;
        f.write_all(&(rate * 2).to_le_bytes())?;
        f.write_all(&2u16.to_le_bytes())?;
        f.write_all(&16u16.to_le_bytes())?;
        f.write_all(b"data")?;
        f.write_all(&len.to_le_bytes())?;
        f.flush()?;
        crate::persist_output(self.file, &self.path, false)?;
        Ok(())
    }
}

pub fn execute(Action::Converse(args): Action) -> Result<Option<Output>> {
    if args
        .say
        .as_ref()
        .is_some_and(|s| s.trim().is_empty() || s.len() > 4096)
    {
        return Err(media::invalid("Use 1–4096 bytes of reply text."));
    }
    let encoding = args.encoding.as_deref().unwrap_or("pcm_s16le");
    if encoding == "mulaw" && args.input.is_some() {
        return Err(media::invalid(
            "--encoding mulaw cannot be combined with --input (file replay sends pcm_s16le).",
        ));
    }
    if encoding == "mulaw" && args.output.is_some() {
        return Err(media::invalid(
            "-o FILE.wav requires pcm_s16le audio. Omit -o and use --jsonl with --encoding mulaw.",
        ));
    }
    let source = args
        .input
        .as_deref()
        .map(|p| RecordingSource::open(Some(p)))
        .transpose()?;
    let rate = source
        .as_ref()
        .map(|s| s.rate)
        .or(args.sample_rate)
        .unwrap_or(if encoding == "mulaw" { 8000 } else { 16000 });
    if encoding == "mulaw" && rate != 8000 {
        return Err(media::invalid(
            "--encoding mulaw requires --sample-rate 8000.",
        ));
    }
    if !matches!(rate, 8000 | 16000 | 24000 | 44100 | 48000) {
        return Err(media::invalid(
            "Duplex input rates: 8000, 16000, 24000, 44100 or 48000 Hz.",
        ));
    }
    if let Some(out_rate) = args.output_sample_rate
        && !matches!(out_rate, 8000 | 16000 | 24000 | 44100 | 48000)
    {
        return Err(media::invalid(
            "Duplex output rates: 8000, 16000, 24000, 44100 or 48000 Hz.",
        ));
    }
    let capture = args.output.as_deref().map(Capture::open).transpose()?;
    let key = auth::business_key(args.use_api_key, "realtime:write")?;
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let session = session(auth::ISSUER, &args, &key, source, rate, capture);
            let cancelled = async {
                while !stopped.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::select! {
                result = tokio::time::timeout(Duration::from_secs(args.timeout), session) => {
                    result.context("Duplex session timed out")?
                }
                _ = cancelled => Err(failure("cancelled", 130, "Duplex session cancelled.")),
            }
        })
}

async fn session(
    issuer: &str,
    args: &Converse,
    key: &str,
    mut source: Option<RecordingSource>,
    rate: u32,
    mut capture: Option<Capture>,
) -> Result<Option<Output>> {
    let mut ws = socket::connect(issuer, "/v1/duplex/converse", key, "live-3", "Duplex").await?;
    let encoding = args.encoding.as_deref().unwrap_or("pcm_s16le");
    let requested_out_rate = args.output_sample_rate.unwrap_or(rate);
    let mut start = json!({
        "type": "session.start",
        "audio": {
            "encoding": encoding,
            "sample_rate": rate,
            "output_sample_rate": requested_out_rate
        },
        "turns": {"eager": true}
    });
    if let Some(nc) = args.noise_cancellation {
        start["audio"]["noise_cancellation"] = json!(nc);
    }
    if let Some(delay) = args.playback_delay_ms {
        start["audio"]["playback_delay_ms"] = json!(delay);
    }
    if args.own_speech.is_some() || args.backchannel_strength.is_some() {
        let mut behavior = Map::new();
        if let Some(own) = &args.own_speech {
            behavior.insert("own_speech".into(), json!(own));
        }
        if let Some(strength) = args.backchannel_strength {
            behavior.insert("backchannel_strength".into(), json!(strength));
        }
        start["behavior"] = Value::Object(behavior);
    }
    if args.interim || args.backchannel_events {
        let mut events = Map::new();
        if args.interim {
            events.insert("interim".into(), json!(true));
        }
        if args.backchannel_events {
            events.insert("backchannel".into(), json!(true));
        }
        start["events"] = Value::Object(events);
    }
    if let Some(voice) = &args.voice {
        start["voice"] = json!({"reference_id":voice});
    }
    if let Some(lang) = &args.language {
        start["language"] = json!(lang);
    }
    ws.send(pack(&start)?).await?;
    let started = tokio::time::timeout(Duration::from_secs(30), next(&mut ws))
        .await
        .context("Duplex session.start timed out")??;
    ensure!(
        started.kind == "session.started",
        "Duplex startup failed: {}",
        started.json()
    );
    if args.jsonl {
        emit(&started.json())?;
    }
    let session_id = started
        .fields
        .get("session_id")
        .and_then(Value::as_str)
        .context("Missing Duplex session ID")?
        .to_owned();
    let negotiated = started.fields.get("audio").unwrap_or(&Value::Null);
    ensure!(
        negotiated["sample_rate"]
            .as_u64()
            .is_none_or(|v| v == u64::from(rate)),
        "Unexpected negotiated input rate"
    );
    let out_rate = u32::try_from(
        negotiated["output_sample_rate"]
            .as_u64()
            .unwrap_or(u64::from(rate)),
    )?;
    ensure!(
        matches!(out_rate, 8000 | 16000 | 24000 | 44100 | 48000),
        "Unexpected negotiated output rate"
    );
    let mut pending = BTreeSet::new();
    let mut input = if let Some(text) = &args.say {
        ws.send(pack(
            &json!({"type":"reply.text","reply_id":"preview","text":text,"last":true}),
        )?)
        .await?;
        pending.insert("preview".to_owned());
        None
    } else {
        Some(stdin_frames())
    };
    let sample_width: usize = if encoding == "mulaw" { 1 } else { 2 };
    let silence_byte: u8 = if encoding == "mulaw" { 0xff } else { 0 };
    let mut queue = VecDeque::new();
    let frame_bytes = (rate as usize / 25) * sample_width;
    let mut clock = tokio::time::interval(Duration::from_millis(40));
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut settle = Instant::now();
    let mut received = 0u64;
    let mut replies = 0;
    let mut last_reply = Value::Null;
    loop {
        if input.is_none()
            && source.is_none()
            && pending.is_empty()
            && queue.is_empty()
            && Instant::now() >= settle
        {
            break;
        }
        tokio::select! {
            frame = async { input.as_mut().unwrap().recv().await }, if input.is_some() => {
                let Some(frame) = frame else {
                    input = None;
                    continue;
                };
                let value = frame?;
                match value["type"].as_str().context("Missing input frame type")? {
                    "audio" => {
                        ensure!(args.input.is_none(), "Choose either --input or caller audio frames on stdin");
                        let data = value["data"].as_str().context("audio.data must be base64 PCM")?;
                        let bytes = STANDARD.decode(data)?;
                        ensure!(
                            !bytes.is_empty()
                                && bytes.len().is_multiple_of(sample_width)
                                && bytes.len() <= (rate as usize / 10) * sample_width,
                            "Use mono audio frames up to 100 ms"
                        );
                        ensure!(
                            queue.len() + bytes.len() <= rate as usize * sample_width * 2,
                            "Pace caller audio in real time"
                        );
                        queue.extend(bytes);
                    }
                    "reply.text" | "reply.cancel" | "listen.pause" | "listen.resume" => {
                        if value["type"] == "reply.text" {
                            pending.insert(value["reply_id"].as_str().context("Missing reply_id")?.to_owned());
                        }
                        ws.send(pack(&value)?).await?;
                    }
                    kind => bail!("Unknown Duplex input frame {kind}"),
                }
            }
            _ = clock.tick() => {
                while queue.len() < frame_bytes && let Some(src) = &mut source {
                    match src.next().await? {
                        Some(samples) => queue.extend(samples),
                        None => source = None,
                    }
                }
                let count = queue.len().min(frame_bytes);
                let mut pcm: Vec<u8> = queue.drain(..count).collect();
                if count > 0 {
                    settle = Instant::now() + Duration::from_secs(3);
                }
                pcm.resize(frame_bytes, silence_byte);
                ws.send(audio_frame(&pcm)?).await?;
            }
            event = next(&mut ws) => {
                let event = event?;
                let mut value = event.json();
                if event.kind == "audio" {
                    let audio = event.data.context("Duplex audio missing audio data")?;
                    ensure!(
                        audio.len().is_multiple_of(sample_width),
                        "Incomplete Duplex audio sample"
                    );
                    received += audio.len() as u64;
                    if let Some(cap) = &mut capture {
                        cap.file.write_all(&audio)?;
                        value["bytes"] = json!(audio.len());
                    } else if args.jsonl {
                        value["data"] = json!(STANDARD.encode(&audio));
                    }
                }
                if args.jsonl {
                    emit(&value)?;
                }
                match event.kind.as_str() {
                    "error" if value["recoverable"] != true || !args.jsonl || input.is_none() => {
                        bail!("Duplex error {}: {}", value["code"], value["message"]);
                    }
                    "reply.done" => {
                        let id = value["reply_id"].as_str().context("Missing reply ID")?;
                        pending.remove(id);
                        ensure!(matches!(value["status"].as_str(), Some("completed" | "interrupted" | "replaced")),
                            "Duplex reply {id} ended with {}", value["status"]);
                        replies += 1;
                        last_reply = value;
                    }
                    _ => {}
                }
            }
        }
    }
    ws.close(reqwest_websocket::CloseCode::Normal, None).await?;
    if args.say.is_some() {
        ensure!(received > 0, "Duplex reply completed without audio");
    }
    if let Some(cap) = capture {
        cap.finish(out_rate, received)?;
    }
    let receipt = json!({"type":"session.finished","session_id":session_id,"audio_bytes":received,"sample_rate":out_rate,"replies":replies,"last_reply":last_reply,"output":args.output});
    if args.jsonl {
        emit(&receipt)?;
        Ok(None)
    } else {
        Ok(Some(Output::new(
            receipt,
            format!("Duplex complete · {replies} replies · {received} audio bytes"),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};
    use tungstenite::Message as Frame;

    #[tokio::test]
    async fn publishes_wav_only_after_reply_finishes() {
        for clean in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let issuer = format!("http://{}", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut ws = tungstenite::accept(stream).unwrap();
                let start: Value = rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
                assert_eq!(start["type"], "session.start");
                let started = json!({"type":"session.started","session_id":"demo","audio":{"sample_rate":16000,"output_sample_rate":24000}});
                ws.send(Frame::binary(rmp_serde::to_vec_named(&started).unwrap()))
                    .unwrap();
                let reply: Value = rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
                assert_eq!(reply["text"], "hello");
                let caller: Event = rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
                assert_eq!(caller.data.unwrap().len(), 1280);
                let Message::Binary(audio) = audio_frame(&[1, 2, 3, 4]).unwrap() else {
                    unreachable!()
                };
                ws.send(Frame::binary(audio.to_vec())).unwrap();
                if clean {
                    let done = json!({"type":"reply.done","reply_id":"preview","status":"completed","heard_text":"hello"});
                    ws.send(Frame::binary(rmp_serde::to_vec_named(&done).unwrap()))
                        .unwrap();
                    while !ws.read().unwrap().is_close() {}
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.wav");
            let args = Converse {
                use_api_key: true,
                say: Some("hello".into()),
                input: None,
                sample_rate: None,
                encoding: None,
                output_sample_rate: None,
                noise_cancellation: None,
                own_speech: None,
                backchannel_strength: None,
                interim: false,
                backchannel_events: false,
                playback_delay_ms: None,
                language: None,
                voice: None,
                output: Some(path.clone()),
                jsonl: false,
                timeout: 5,
            };
            let capture = Capture::open(&path).unwrap();
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                session(&issuer, &args, "fixture", None, 16000, Some(capture)),
            )
            .await
            .unwrap();
            server.join().unwrap();
            if clean {
                let data = result.unwrap().unwrap().data;
                assert_eq!(data["last_reply"]["heard_text"], "hello");
                let wav = std::fs::read(path).unwrap();
                assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24000);
                assert_eq!(&wav[44..], &[1, 2, 3, 4]);
            } else {
                assert!(result.is_err());
                assert_eq!(dir.path().read_dir().unwrap().count(), 0);
            }
        }
    }
}
