use super::{Report, Snapshot, Timeline, stream_error};
use crate::{failure, production::Tts, terminal};
use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use reqwest_websocket::Message;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fmt,
    fs::File,
    io::{self, IsTerminal, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

#[derive(Debug)]
pub(in crate::production) struct EmptyInteractiveSession;
impl fmt::Display for EmptyInteractiveSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("No text entered.")
    }
}
impl std::error::Error for EmptyInteractiveSession {}

// A pipe can split a multibyte character or pause between words without sending a newline.
struct TextChunks {
    source: Box<dyn Read + Send>,
    incomplete: Vec<u8>,
}
impl TextChunks {
    fn next(&mut self) -> Result<Option<String>> {
        loop {
            let mut buf = [0; 4096];
            let n = match self.source.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => r.map_err(|_| failure("invalid_input", 2, "Cannot read live text input."))?,
            };
            if n == 0 {
                if !self.incomplete.is_empty() {
                    return Err(failure(
                        "invalid_input",
                        2,
                        "Live input ends inside a UTF-8 character.",
                    ));
                }
                return Ok(None);
            }
            let mut bytes = std::mem::take(&mut self.incomplete);
            bytes.extend_from_slice(&buf[..n]);
            let len = match std::str::from_utf8(&bytes) {
                Ok(_) => bytes.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(_) => {
                    return Err(failure(
                        "invalid_input",
                        2,
                        "Live input must be UTF-8 text.",
                    ));
                }
            };
            self.incomplete = bytes.split_off(len);
            if len > 0 {
                return Ok(Some(String::from_utf8(bytes)?));
            }
        }
    }
}

pub(in crate::production) struct Input {
    plain: bool,
    first: Option<String>,
    rest: TextChunks,
    interactive_tty: bool,
}
impl Input {
    pub(in crate::production) fn open(args: &Tts, show_prompts: bool) -> Result<Self> {
        let reader: Box<dyn Read + Send> = if let Some(text) = &args.text {
            Box::new(io::Cursor::new(text.clone().into_bytes()))
        } else if let Some(file) = &args.file {
            Box::new(
                File::open(file)
                    .map_err(|_| failure("invalid_input", 2, "Cannot open live text file."))?,
            )
        } else {
            if io::stdin().is_terminal() {
                return Ok(Self {
                    plain: args.options.websocket,
                    first: None,
                    rest: TextChunks {
                        source: Box::new(io::stdin()),
                        incomplete: vec![],
                    },
                    interactive_tty: show_prompts && io::stderr().is_terminal(),
                });
            }
            Box::new(io::stdin())
        };
        let mut rest = TextChunks {
            source: reader,
            incomplete: vec![],
        };
        loop {
            let first = rest.next()?.ok_or_else(|| {
                failure(
                    "invalid_input",
                    2,
                    "Provide nonempty text for live synthesis.",
                )
            })?;
            if !first.trim().is_empty() {
                return Ok(Self {
                    plain: args.options.websocket,
                    first: Some(first),
                    rest,
                    interactive_tty: false,
                });
            }
        }
    }

    fn channel(self) -> mpsc::Receiver<Result<String>> {
        let (tx, rx) = mpsc::channel(4);
        // A terminal read can stay blocked while the server sends audio or closes the session.
        thread::spawn(move || {
            let mut source = self.rest;
            let mut item = match self.first {
                Some(first) => Ok(Some(first)),
                None => source.next(),
            };
            loop {
                match item {
                    Ok(Some(s)) => {
                        if tx.blocking_send(Ok(s)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = tx.blocking_send(Err(e));
                        break;
                    }
                }
                item = source.next();
            }
        });
        rx
    }
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum ServerEvent {
    Audio {
        #[serde(with = "serde_bytes")]
        audio: Vec<u8>,
        chunk_seq: Option<u64>,
        chunk_audio_offset_sec: Option<f64>,
        alignment: Option<Snapshot>,
    },
    Finish {
        reason: String,
        message: Option<String>,
    },
    Error {
        error: String,
    },
}

fn pack(event: Value) -> Result<Message> {
    Ok(Message::Binary(rmp_serde::to_vec_named(&event)?.into()))
}

pub(super) async fn run(
    issuer: &str,
    bearer: &str,
    model: &str,
    payload: super::Payload,
    input: Input,
    tx: mpsc::Sender<Vec<u8>>,
    started: Instant,
) -> Result<(u64, Option<Report>)> {
    let plain = input.plain;
    let interactive = input.interactive_tty;
    let socket = crate::socket::connect(
        issuer,
        if plain {
            "/v1/tts/live"
        } else {
            "/v1/tts/live/with-timestamp"
        },
        bearer,
        model,
        "Live TTS",
    )
    .await?;
    let headers = started.elapsed().as_millis() as u64;
    let (mut writer, mut reader) = socket.split();
    #[derive(serde::Serialize)]
    struct Start {
        event: &'static str,
        request: super::Payload,
    }
    writer
        .send(Message::Binary(
            rmp_serde::to_vec_named(&Start {
                event: "start",
                request: payload,
            })?
            .into(),
        ))
        .await
        .map_err(|_| stream_error())?;
    if interactive {
        let _ = write!(
            io::stderr(),
            "Connected ({model}). Type a line and press Return to speak (Ctrl-D to finish).\n> "
        );
        let _ = io::stderr().flush();
    }
    let pending_line: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let sent_any = Arc::new(AtomicBool::new(false));
    let send_pending = Arc::clone(&pending_line);
    let send_any = Arc::clone(&sent_any);
    let send = async {
        let mut input = input.channel();
        while let Some(fragment) = input.recv().await {
            for part in fragment?.split_inclusive('\n') {
                let has_text = !part.trim().is_empty();
                if has_text {
                    send_any.store(true, Ordering::Relaxed);
                }
                if !has_text && interactive && part.ends_with('\n') {
                    let _ = write!(io::stderr(), "> ");
                    let _ = io::stderr().flush();
                    continue;
                }
                writer
                    .send(pack(json!({"event":"text","text":part}))?)
                    .await
                    .map_err(|_| stream_error())?;
                if part.ends_with('\n') {
                    writer
                        .send(pack(json!({"event":"flush"}))?)
                        .await
                        .map_err(|_| stream_error())?;
                    if interactive && has_text {
                        *send_pending.lock().unwrap() = Some(Instant::now());
                        let _ = write!(io::stderr(), "◌ Synthesizing…");
                        let _ = io::stderr().flush();
                    }
                }
            }
        }
        writer
            .send(pack(json!({"event":"stop"}))?)
            .await
            .map_err(|_| stream_error())
    };
    let recv_pending = Arc::clone(&pending_line);
    let receive = async {
        let mut timeline = Timeline::default();
        while let Some(frame) = reader.next().await {
            match frame.map_err(|_| stream_error())? {
                Message::Binary(bytes) => match rmp_serde::from_slice(&bytes)
                    .context("Invalid live TTS MessagePack frame.")?
                {
                    ServerEvent::Audio {
                        audio,
                        chunk_seq,
                        chunk_audio_offset_sec,
                        alignment,
                    } => {
                        if !plain {
                            timeline.observe(
                                chunk_seq.context("Missing chunk sequence")?,
                                chunk_audio_offset_sec.context("Missing chunk offset")?,
                                alignment,
                            )?;
                        }
                        if !audio.is_empty() {
                            if interactive && let Some(t0) = recv_pending.lock().unwrap().take() {
                                let ms = t0.elapsed().as_millis();
                                let _ =
                                    write!(io::stderr(), "\r\x1b[K● Playing (TTFA {ms} ms)…\n> ");
                                let _ = io::stderr().flush();
                            }
                            tx.send(audio).await.context("Audio consumer closed.")?;
                        }
                    }
                    ServerEvent::Finish { reason, .. } if reason == "stop" => {
                        return if plain {
                            Ok(None)
                        } else {
                            timeline.finish("websocket").map(Some)
                        };
                    }
                    ServerEvent::Finish { message, .. } => bail!(
                        "Live synthesis failed: {}",
                        terminal::one_line(message.as_deref().unwrap_or("server error"))
                    ),
                    ServerEvent::Error { error } => {
                        bail!("Live synthesis failed: {}", terminal::one_line(&error))
                    }
                },
                Message::Close { .. } => break,
                _ => {}
            }
        }
        Err(stream_error())
    };
    tokio::pin!(receive);
    let report = tokio::select! {
        biased;
        result=send=>{
            result?;
            if interactive && !sent_any.load(Ordering::Relaxed) {
                let _ = writeln!(io::stderr(), "\r\x1b[KNo text entered.");
                return Err(EmptyInteractiveSession.into());
            }
            if interactive {
                let _ = write!(io::stderr(), "\r\x1b[K");
                let _ = io::stderr().flush();
            }
            tokio::time::timeout(Duration::from_secs(300),receive).await.map_err(|_|stream_error())??
        },
        result=&mut receive=>{result?;bail!("Live TTS finished before all input was sent.");},
        _=tx.closed()=>bail!("Audio consumer closed."),
    };
    Ok((headers, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;
    use std::{
        io::Cursor,
        net::{TcpListener, TcpStream},
        sync::mpsc as sync,
    };
    use tungstenite::{Message as Frame, WebSocket};

    struct AfterAudio(Option<sync::Receiver<()>>);
    impl Read for AfterAudio {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            let Some(gate) = self.0.take() else {
                return Ok(0);
            };
            gate.recv_timeout(Duration::from_secs(5))
                .expect("first audio before second input");
            (&b"second"[..]).read(dst)
        }
    }

    fn next(socket: &mut WebSocket<TcpStream>) -> Value {
        let Frame::Binary(bytes) = socket.read().unwrap() else {
            panic!("expected binary frame");
        };
        rmp_serde::from_slice(&bytes).unwrap()
    }

    #[derive(Serialize)]
    struct FrameData<'a> {
        event: &'a str,
        #[serde(with = "serde_bytes")]
        audio: &'a [u8],
        #[serde(skip_serializing_if = "Option::is_none")]
        chunk_seq: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        chunk_audio_offset_sec: Option<f64>,
        alignment: Value,
    }

    #[tokio::test]
    async fn receives_audio_while_input_is_open_and_requires_clean_finish() {
        for (plain, finish) in [false, true]
            .into_iter()
            .flat_map(|plain| ["stop", "error", "disconnect"].map(|finish| (plain, finish)))
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let issuer = format!("http://{}", listener.local_addr().unwrap());
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut socket = tungstenite::accept(stream).unwrap();
                let start = next(&mut socket);
                assert_eq!(
                    start,
                    json!({"event":"start","request":{"text":"","format":"mp3"}})
                );
                assert_eq!(next(&mut socket), json!({"event":"text","text":"first\n"}));
                assert_eq!(next(&mut socket), json!({"event":"flush"}));
                let mut frame = FrameData {
                    event: "audio",
                    audio: b"abc",
                    chunk_seq: (!plain).then_some(0),
                    chunk_audio_offset_sec: (!plain).then_some(0.),
                    alignment: Value::Null,
                };
                socket
                    .send(Frame::binary(rmp_serde::to_vec_named(&frame).unwrap()))
                    .unwrap();
                assert_eq!(next(&mut socket), json!({"event":"text","text":"second"}));
                assert_eq!(next(&mut socket), json!({"event":"stop"}));
                frame.audio = &[];
                frame.alignment = json!({"segments":[{"text":"first", "start":0.1, "end":0.4}]});
                socket
                    .send(Frame::binary(rmp_serde::to_vec_named(&frame).unwrap()))
                    .unwrap();
                if finish != "disconnect" {
                    let value = json!({"event":"finish","reason":finish});
                    socket
                        .send(Frame::binary(rmp_serde::to_vec_named(&value).unwrap()))
                        .unwrap();
                }
            });
            let (open, gate) = sync::channel();
            let input = Input {
                plain,
                first: Some("first\n".into()),
                rest: TextChunks {
                    source: Box::new(AfterAudio(Some(gate))),
                    incomplete: Vec::new(),
                },
                interactive_tty: false,
            };
            let (tx, mut rx) = mpsc::channel(1);
            let session = run(
                &issuer,
                "fixture",
                "s3-pro",
                json!({"text":"","format":"mp3"}).into(),
                input,
                tx,
                Instant::now(),
            );
            let consume = async {
                assert_eq!(rx.recv().await.unwrap(), b"abc");
                open.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(session, consume);
            server.join().unwrap();
            if finish == "stop" {
                let (_, report) = result.unwrap();
                if plain {
                    assert!(report.is_none());
                } else {
                    assert_eq!(report.unwrap().segments[0].text, "first");
                }
            } else {
                assert!(result.is_err(), "{finish}");
            }
        }
    }

    #[test]
    fn split_utf8_is_preserved_and_truncated_utf8_is_rejected() {
        let text = "a".repeat(4095) + "好";
        let mut input = TextChunks {
            source: Box::new(Cursor::new(text.clone())),
            incomplete: Vec::new(),
        };
        assert_eq!(
            input.next().unwrap().unwrap() + &input.next().unwrap().unwrap(),
            text
        );
        assert!(input.next().unwrap().is_none());
        input.source = Box::new(Cursor::new(vec![0xe2, 0x82]));
        assert!(input.next().is_err());
    }
}
