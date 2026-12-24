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
    let model = args.model.as_deref().unwrap_or("transcribe-stream-2");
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
    if model == "transcribe-stream-2" {
        if let Some(fmt) = &args.pro.text_format {
            results["text_format"] = json!(fmt);
        }
        if let Some(verbatim) = args.pro.verbatim {
            results["verbatim"] = json!(verbatim);
        }
        if let Some(primary) = args.primary_speaker {
            results["primary_speaker"] = json!(primary);
        }
        if let Some(diarization_mode) = &args.pro.diarization_mode {
            results["diarization_mode"] = json!(diarization_mode);
        }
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
        let parse = |extra: &[&str]| {
            let crate::Command::Asr(args) = crate::Cli::try_parse_from(
                ["fa", "asr", "--live", "tests/fixtures/tone.mp3"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            )
            .unwrap()
            .command
            else {
                unreachable!()
            };
            build_config(&args, 16000)
        };

        // Defaults keep old behavior: diarize=false, verbatim and diarization_mode omitted (never null).
        let default_cfg = parse(&[]);
        assert_eq!(default_cfg["turn_detection"]["mode"], "auto");
        assert_eq!(default_cfg["results"]["diarize"], false);
        assert!(default_cfg["results"].get("verbatim").is_none());
        assert!(default_cfg["results"].get("diarization_mode").is_none());

        // --diarize true alone does not emit diarization_mode.
        let diarize_only = parse(&["--diarize", "true"]);
        assert_eq!(diarize_only["results"]["diarize"], true);
        assert!(diarize_only["results"].get("diarization_mode").is_none());

        // Stream 2 forwards verbatim true/false and diarization_mode standard/pro.
        for verbatim in ["true", "false"] {
            let cfg = parse(&["--verbatim", verbatim]);
            assert_eq!(cfg["results"]["verbatim"], json!(verbatim == "true"));
        }
        for mode in ["standard", "pro"] {
            let cfg = parse(&["--diarize", "true", "--diarization-mode", mode]);
            assert_eq!(cfg["results"]["diarize"], true);
            assert_eq!(cfg["results"]["diarization_mode"], mode);
        }

        let full = parse(&[
            "--diarize",
            "true",
            "--diarization-mode",
            "pro",
            "--verbatim",
            "false",
            "--tag-audio-events",
            "true",
            "--text-format",
            "written",
            "--primary-speaker",
            "true",
            "--eager",
            "--keyterm",
            "Fish Audio",
        ]);
        assert_eq!(full["turn_detection"]["mode"], "auto");
        assert_eq!(full["turn_detection"]["eager"], true);
        assert_eq!(full["results"]["diarize"], true);
        assert_eq!(full["results"]["diarization_mode"], "pro");
        assert_eq!(full["results"]["verbatim"], false);
        assert_eq!(full["results"]["tag_audio_events"], true);
        assert_eq!(full["results"]["text_format"], "written");
        assert_eq!(full["results"]["primary_speaker"], true);
        assert_eq!(full["context"]["terms"], json!(["Fish Audio"]));

        // Legacy transcribe-stream-1 never receives Stream 2 fields.
        let legacy = parse(&["--model", "transcribe-stream-1"]);
        assert_eq!(legacy["results"]["diarize"], false);
        for key in [
            "verbatim",
            "diarization_mode",
            "text_format",
            "primary_speaker",
        ] {
            assert!(legacy["results"].get(key).is_none(), "{key}");
        }
    }

    #[tokio::test]
    async fn startup_frame_delivers_stream2_options_and_never_replays_on_error() {
        use clap::Parser;
        let parse_args = |extra: &[&str]| {
            let crate::Command::Asr(args) = crate::Cli::try_parse_from(
                ["fa", "asr", "--live", "tests/fixtures/tone.mp3"]
                    .into_iter()
                    .chain(extra.iter().copied()),
            )
            .unwrap()
            .command
            else {
                unreachable!()
            };
            args
        };

        // 1) Stream 2 startup frame with verbatim=false and diarization_mode=pro, draft revisions -> committed.
        let args = parse_args(&[
            "--verbatim",
            "false",
            "--diarize",
            "true",
            "--diarization-mode",
            "pro",
        ]);
        let cfg = build_config(&args, 16000);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let (_stop, stopped) = watch::channel(false);
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut seen_model = None;
            let mut ws = tungstenite::accept_hdr(
                stream,
                |req: &tungstenite::handshake::server::Request,
                 resp: tungstenite::handshake::server::Response| {
                    seen_model = req
                        .headers()
                        .get("model")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    Ok(resp)
                },
            )
            .unwrap();
            assert_eq!(seen_model.as_deref(), Some("transcribe-stream-2"));
            let first: Value = rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
            assert_eq!(first["type"], "config");
            assert_eq!(first["results"]["verbatim"], false);
            assert_eq!(first["results"]["diarize"], true);
            assert_eq!(first["results"]["diarization_mode"], "pro");
            ws.send(frame(json!({
                "type": "session_started",
                "request_id": "req-s2",
                "config": {
                    "model": "transcribe-stream-2",
                    "results": {
                        "diarize": true,
                        "diarization_mode": "pro",
                        "verbatim": false
                    }
                }
            })))
            .unwrap();
            let audio: ClientFrame =
                rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
            assert_eq!(audio.kind, "audio");
            // Provisional speaker label revises across drafts before final committed turn.
            ws.send(frame(json!({
                "type": "draft",
                "turn_index": 0,
                "text": "<|speaker:0|> hello",
                "settled_text": ""
            })))
            .unwrap();
            ws.send(frame(json!({
                "type": "draft",
                "turn_index": 0,
                "text": "<|speaker:1|> hello world",
                "settled_text": "<|speaker:1|> hello"
            })))
            .unwrap();
            let done_msg: ClientFrame =
                rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
            assert_eq!(done_msg.kind, "audio_done");
            ws.send(frame(json!({
                "type": "committed",
                "turn_index": 0,
                "audio_start_ms": 0,
                "audio_end_ms": 40,
                "text": "<|speaker:1|> Hello world."
            })))
            .unwrap();
            ws.send(frame(json!({
                "type": "session_done",
                "stats": {"audio_ms": 40, "turns": 1}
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
        drop(tx);
        let source = Source {
            rate: 16000,
            frames: rx,
            mic: None,
        };
        let mut report = Report::new(true, false, false, false);
        let out = session(ws, cfg, source, true, &mut report, stopped, None)
            .await
            .and_then(|done| report.finish(done, "transcribe-stream-2"))
            .unwrap()
            .unwrap();
        worker.join().unwrap();
        assert_eq!(out.data["text"], "<|speaker:1|> Hello world.");
        assert_eq!(out.data["turns"].as_array().unwrap().len(), 1);

        // 2) Legacy transcribe-stream-1 omits Stream 2 fields and fails cleanly on invalid_config without retry.
        let legacy_args = parse_args(&["--model", "transcribe-stream-1"]);
        let legacy_cfg = build_config(&legacy_args, 16000);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let (_stop2, stopped2) = watch::channel(false);
        let worker = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            let mut ws = tungstenite::accept(stream).unwrap();
            let first: Value = rmp_serde::from_slice(&ws.read().unwrap().into_data()).unwrap();
            assert_eq!(first["type"], "config");
            assert!(first["results"].get("verbatim").is_none());
            assert!(first["results"].get("diarization_mode").is_none());
            ws.send(frame(json!({
                "type": "error",
                "code": 400,
                "error_type": "invalid_config",
                "message": "Unsupported config option"
            })))
            .unwrap();
            let _ = ws.close(Some(tungstenite::protocol::CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Library(4400),
                reason: "invalid_config".into(),
            }));
        });
        let ws = socket::connect(
            &issuer,
            "/v1/asr/realtime",
            "fixture",
            "transcribe-stream-1",
            "Realtime ASR",
        )
        .await
        .unwrap();
        let (_tx2, rx2) = mpsc::channel(1);
        let source = Source {
            rate: 16000,
            frames: rx2,
            mic: None,
        };
        let mut report = Report::new(true, false, false, false);
        let err = session(ws, legacy_cfg, source, true, &mut report, stopped2, None)
            .await
            .unwrap_err();
        worker.join().unwrap();
        assert!(err.to_string().contains("Unsupported config option"));
    }
}
