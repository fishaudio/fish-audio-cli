mod input;
mod mic;
mod report;

use super::Args;
use crate::{Output, auth, failure, socket, terminal};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt, stream::SplitSink};
use input::Source;
pub(crate) use input::Source as RecordingSource;
use report::Report;
use reqwest_websocket::{Message, WebSocket};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, MissedTickBehavior, timeout},
};

fn build_config(args: &Args, sample_rate: u32) -> Value {
    let mode = args.turn_mode.as_deref().unwrap_or("auto");
    let mut turn_detection = json!({"mode": mode});
    if let Some(ms) = args.silence_timeout_ms {
        turn_detection["silence_timeout_ms"] = json!(ms);
    }
    if args.eager {
        turn_detection["eager"] = json!(true);
    }
    let mut results = json!({
        "drafts": true,
        "diarize": args.pro.diarize.as_deref() == Some("true"),
        "ignore_timestamps": !args.timestamps,
        "tag_audio_events": args.pro.tag_audio_events.unwrap_or(false),
    });
    if let Some(fmt) = &args.pro.text_format {
        results["text_format"] = json!(fmt);
    }
    if let Some(primary) = args.primary_speaker {
        results["primary_speaker"] = json!(primary);
    }
    let mut config = json!({
        "type": "config",
        "audio": {"format": "pcm_s16le", "sample_rate": sample_rate, "channels": 1},
        "turn_detection": turn_detection,
        "results": results,
    });
    if let Some(lang) = &args.language {
        config["language_hints"] = json!([lang]);
    }
    if !args.pro.keyterms.is_empty() {
        config["context"] = json!({"terms": args.pro.keyterms});
    }
    config
}

fn pcm_level(bytes: &[u8]) -> u8 {
    let mut peak = 0.0_f32;
    for pair in bytes.as_chunks::<2>().0.iter().step_by(4) {
        let sample = i16::from_le_bytes(*pair);
        peak = peak.max((f32::from(sample) / 32768.0).abs());
    }
    if peak <= 0.0 {
        return 0;
    }
    let db = 20.0 * peak.log10();
    ((db + 54.0) / 7.0).clamp(0.0, 7.0) as u8
}

pub(super) fn execute(args: Args, json_output: bool) -> Result<Option<Output>> {
    let source = Source::open(args.input.as_deref())?;
    let (interrupt, stop) = watch::channel(false);
    let microphone = args.mic;
    ctrlc::set_handler(move || {
        if !microphone || interrupt.send_replace(true) {
            std::process::exit(130);
        }
    })?;
    let loading = terminal::loading("Connecting to realtime ASR", json_output || args.jsonl);
    let bearer = auth::business_key(args.use_api_key, "stt:write")?;
    if *stop.borrow() {
        return Err(failure("cancelled", 130, "Cancelled before recording."));
    }
    let model = args.model.as_deref().unwrap_or("transcribe-stream-2");
    let config = build_config(&args, source.rate);
    let fast = args.fast;
    let mut report = Report::new(json_output, args.jsonl, args.timestamps, microphone);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let ws = socket::connect(
            auth::ISSUER,
            "/v1/asr/realtime",
            &bearer,
            model,
            "Realtime ASR",
        )
        .await?;
        let done = session(ws, config, source, fast, &mut report, stop, loading).await?;
        report.finish(done, model)
    })
}

fn pack(value: &impl Serialize) -> Result<Message> {
    Ok(Message::Binary(rmp_serde::to_vec_named(value)?.into()))
}

fn interrupted() -> anyhow::Error {
    failure(
        "transcription_incomplete",
        1,
        "Realtime ASR ended before confirmation. The transcript may be incomplete. Check team usage before starting another session.",
    )
}

async fn event(reader: &mut futures_util::stream::SplitStream<WebSocket>) -> Result<Value> {
    while let Some(frame) = reader.next().await {
        match frame.map_err(|_| interrupted())? {
            Message::Binary(bytes) => {
                let value: Value =
                    rmp_serde::from_slice(&bytes).context("Invalid realtime ASR event.")?;
                let kind = value["type"]
                    .as_str()
                    .context("Missing realtime ASR event type.")?;
                if kind == "error" {
                    bail!(
                        "Realtime ASR: {}",
                        terminal::one_line(
                            value["message"]
                                .as_str()
                                .unwrap_or("The service rejected the session.")
                        )
                    );
                }
                return Ok(value);
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close { .. } => break,
            _ => bail!("Expected a binary realtime ASR event."),
        }
    }
    Err(interrupted())
}

async fn session(
    ws: WebSocket,
    config: Value,
    mut source: Source,
    fast: bool,
    report: &mut Report,
    stop: watch::Receiver<bool>,
    loading: Option<terminal::Animation>,
) -> Result<Value> {
    let (mut writer, mut reader) = ws.split();
    writer
        .send(pack(&config)?)
        .await
        .map_err(|_| interrupted())?;
    let ready = timeout(Duration::from_secs(15), event(&mut reader))
        .await
        .context("Timed out waiting for realtime ASR to start.")??;
    ensure!(
        ready["type"] == "session_started",
        "Expected a realtime ASR session acknowledgment."
    );
    drop(loading);
    report.started(&ready)?;
    if !*stop.borrow() {
        source.start()?;
        if io::stderr().is_terminal() && source.mic.is_some() && !report.is_interactive() {
            eprintln!("Listening… Press Ctrl-C to finish.");
        }
    }
    let level = Arc::new(AtomicU8::new(0));
    let sent_ms_counter = Arc::new(AtomicU64::new(0));
    let send = send_audio(
        &mut writer,
        source,
        fast,
        stop,
        Arc::clone(&level),
        Arc::clone(&sent_ms_counter),
    );
    let receive = async {
        let mut ticker = tokio::time::interval(Duration::from_millis(120));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let interactive = report.is_interactive();
        loop {
            tokio::select! {
                ev = event(&mut reader) => {
                    let e = ev?;
                    match e["type"].as_str() {
                        Some("session_done") => return Ok::<_, anyhow::Error>(e),
                        Some("draft" | "committed") => {
                            report.update(e, level.load(Ordering::Relaxed))?;
                        }
                        _ => {}
                    }
                }
                _ = ticker.tick(), if interactive => {
                    let _ = report.tick(
                        level.load(Ordering::Relaxed),
                        sent_ms_counter.load(Ordering::Relaxed),
                    );
                }
            }
        }
    };
    tokio::pin!(receive);
    let (sent_ms, done) = tokio::select! {
        biased;
        sent = send => {
            let ms = sent?;
            let done = timeout(Duration::from_secs(45), receive)
                .await.map_err(|_| interrupted())??;
            (ms, done)
        }
        result = &mut receive => {
            result?;
            return Err(interrupted());
        }
    };
    let acknowledged = done["stats"]["audio_ms"]
        .as_u64()
        .context("Missing final realtime ASR audio duration.")?;
    // The service can round a partial frame to its processing interval.
    ensure!(
        acknowledged.abs_diff(sent_ms) <= 20,
        "Realtime ASR acknowledged {acknowledged} ms of {sent_ms} ms. The transcript is incomplete."
    );
    Ok(done)
}

#[derive(Serialize)]
struct AudioFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(with = "serde_bytes")]
    data: &'a [u8],
}

async fn send_audio(
    writer: &mut SplitSink<WebSocket, Message>,
    mut source: Source,
    fast: bool,
    mut stop: watch::Receiver<bool>,
    level: Arc<AtomicU8>,
    sent_ms_counter: Arc<AtomicU64>,
) -> Result<u64> {
    let pace = source.mic.is_none();
    let speed = if fast { 8.0 } else { 1.0 };
    let rate = u64::from(source.rate);
    let mut samples = 0_u64;
    let mut stopped = false;
    let start = Instant::now();
    loop {
        let bytes = tokio::select! {
            biased;
            changed = stop.changed(), if !stopped => {
                changed.context("Lost ASR stop signal.")?;
                source.stop()?;
                stopped = true;
                continue;
            }
            chunk = source.next() => match chunk? {
                Some(data) => data,
                None => break,
            },
        };
        if pace {
            tokio::time::sleep_until(
                start + Duration::from_secs_f64(samples as f64 / (rate as f64 * speed)),
            )
            .await;
        }
        level.store(pcm_level(&bytes), Ordering::Relaxed);
        samples += bytes.len() as u64 / 2;
        sent_ms_counter.store(samples * 1000 / rate, Ordering::Relaxed);
        timeout(
            Duration::from_secs(15),
            writer.send(pack(&AudioFrame {
                kind: "audio",
                data: &bytes,
            })?),
        )
        .await
        .map_err(|_| interrupted())?
        .map_err(|_| interrupted())?;
    }
    timeout(
        Duration::from_secs(15),
        writer.send(pack(&json!({"type":"audio_done"}))?),
    )
    .await
    .map_err(|_| interrupted())?
    .map_err(|_| interrupted())?;
    Ok(samples * 1000 / rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, thread};
    use tokio::sync::mpsc;
    use tungstenite::Message as Frame;

    fn frame(event: Value) -> Frame {
        Frame::binary(rmp_serde::to_vec_named(&event).unwrap())
    }

    #[derive(serde::Deserialize)]
    struct ClientFrame {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default, with = "serde_bytes")]
        data: Vec<u8>,
    }

    #[tokio::test]
    async fn stops_capture_drains_the_final_turn_and_rejects_a_partial_session() {
        for outcome in ["complete", "close", "duration", "turns", "error"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let issuer = format!("http://{}", listener.local_addr().unwrap());
            let (stop, stopped) = watch::channel(false);
            let worker = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut ws = tungstenite::accept(stream).unwrap();
                let next = |ws: &mut tungstenite::WebSocket<_>| -> ClientFrame {
                    let msg = ws.read().unwrap();
                    rmp_serde::from_slice(&msg.into_data()).unwrap()
                };
                assert_eq!(next(&mut ws).kind, "config");
                ws.send(frame(json!({"type":"session_started","request_id":"test"})))
                    .unwrap();
                let audio = next(&mut ws);
                assert_eq!(audio.kind, "audio");
                assert_eq!(audio.data, vec![0; 1280]);
                ws.send(frame(json!({"type":"draft","turn_index":0,"text":"hel"})))
                    .unwrap();
                // The producer remains open: get audio_done by signalling a graceful stop.
                stop.send(true).unwrap();
                assert_eq!(next(&mut ws).kind, "audio_done");
                if outcome == "close" {
                    return;
                }
                if outcome == "error" {
                    ws.send(frame(json!({"type":"error","message":"Invalid audio."})))
                        .unwrap();
                    return;
                }
                let final_turn = json!({"type":"committed","turn_index":0,"audio_start_ms":0,"audio_end_ms":40,"text":"hello"});
                ws.send(frame(final_turn.clone())).unwrap();
                ws.send(frame(final_turn)).unwrap();
                let audio_ms = if outcome == "duration" { 900 } else { 40 };
                let turns = if outcome == "turns" { 2 } else { 1 };
                ws.send(frame(json!({
                    "type": "session_done",
                    "stats": {"audio_ms": audio_ms, "turns": turns}
                })))
                .unwrap();
            });
            let ws = socket::connect(
                &issuer,
                "/v1/asr/realtime",
                "fixture",
                "transcribe-stream-2",
                "Realtime ASR",
            )
            .await
            .unwrap();
            let (tx, rx) = mpsc::channel(1);
            tx.send(Ok(vec![0; 1280])).await.unwrap();
            let source = Source {
                rate: 16000,
                frames: rx,
                mic: None,
            };
            let mut report = Report::new(true, false, false, false);
            let result = session(
                ws,
                json!({"type":"config"}),
                source,
                false,
                &mut report,
                stopped,
                None,
            )
            .await
            .and_then(|done| report.finish(done, "transcribe-stream-2"));
            worker.join().unwrap();
            if outcome == "complete" {
                let data = result.unwrap().unwrap().data;
                assert_eq!(data["text"], "hello");
                assert_eq!(data["turns"].as_array().unwrap().len(), 1);
                assert_eq!(data["duration_ms"], 40);
            } else {
                assert!(result.is_err(), "{outcome}");
            }
        }
    }

    #[test]
    fn silent_session_returns_an_empty_transcript() {
        let mut report = Report::new(true, false, false, false);
        let out = report
            .finish(
                json!({"stats":{"turns":0,"audio_ms":200}}),
                "transcribe-stream-2",
            )
            .unwrap()
            .unwrap();
        assert_eq!(out.data["text"], "");
        assert_eq!(out.data["turns"], json!([]));
    }

    #[test]
    fn build_config_defaults_to_auto_and_forwards_live_options() {
        use clap::Parser;
        let crate::Command::Asr(args) = crate::Cli::try_parse_from([
            "fa",
            "asr",
            "--live",
            "tests/fixtures/tone.mp3",
            "--diarize",
            "true",
            "--tag-audio-events",
            "true",
            "--text-format",
            "written",
            "--primary-speaker",
            "true",
            "--eager",
            "--keyterm",
            "Fish Audio",
        ])
        .unwrap()
        .command
        else {
            unreachable!()
        };
        let cfg = build_config(&args, 16000);
        assert_eq!(cfg["turn_detection"]["mode"], "auto");
        assert_eq!(cfg["turn_detection"]["eager"], true);
        assert_eq!(cfg["results"]["diarize"], true);
        assert_eq!(cfg["results"]["tag_audio_events"], true);
        assert_eq!(cfg["results"]["text_format"], "written");
        assert_eq!(cfg["results"]["primary_speaker"], true);
        assert_eq!(cfg["context"]["terms"], json!(["Fish Audio"]));
    }
}
