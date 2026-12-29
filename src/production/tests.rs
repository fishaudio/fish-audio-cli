use super::*;
use serde_json::Value;
use std::thread;
use tiny_http::{Response, Server};
const TONE: &[u8] = include_bytes!("../../tests/fixtures/tone.mp3");

#[test]
fn paid_request_uses_device_key_directly_and_saves_only_playable_audio() {
    for (body, ok, model, latency) in [
        (TONE, true, "s2.1-pro", "normal"),
        (TONE, true, "s3-pro", "low"),
        (&b"invalid response"[..], false, "s3-pro", "balanced"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let args = Tts {
            action: None,
            options: Default::default(),
            text: Some("hello".into()),
            file: None,
            stdin: false,
            model: model.into(),
            latency: latency.into(),
            voice: Some("test-voice".into()),
            timestamps: false,
            live: false,
            dictionaries: vec![
                "0123456789abcdef0123456789abcdef:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    .parse()
                    .unwrap(),
            ],
            output: Some(dir.path().join("audio.mp3")),
            play: false,
            srt: None,
            vtt: None,
            use_api_key: false,
        };
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let listener = thread::spawn(move || {
            let path = "/v1/tts";
            let credential = "Bearer fixture-once";
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), path);
            crate::assert_api_agent(&req);
            assert!(
                req.headers()
                    .iter()
                    .any(|h| h.field.equiv("Authorization") && h.value.as_str() == credential)
            );
            assert!(
                req.headers()
                    .iter()
                    .any(|h| h.field.equiv("model") && h.value.as_str() == model)
            );
            let data: Value = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(
                data,
                json!({"text":"hello","format":"mp3","reference_id":"test-voice","latency":latency,"pronunciation_dictionary":[{"id":"0123456789abcdef0123456789abcdef","version":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]})
            );
            req.respond(Response::from_data(body)).unwrap();
        });
        let c = auth::http().unwrap();
        let result = generate(
            &c,
            &base,
            "fixture-once",
            &args,
            None,
            AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap(),
        );
        listener.join().unwrap();
        assert_eq!(result.is_ok(), ok, "{result:?}");
        assert_eq!(args.output.as_ref().unwrap().exists(), ok);
        if ok {
            let stats = result.unwrap();
            assert!(stats.ticket_ms.is_none());
            assert!(stats.stream.ttfa_ms.is_none());
            assert_eq!(std::fs::read(args.output.as_ref().unwrap()).unwrap(), TONE);
            assert!(
                AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).is_err()
            );
        }
    }
}
#[test]
fn insufficient_credit_stops_before_synthesis() {
    let dir = tempfile::tempdir().unwrap();
    let args = Tts {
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
        output: Some(dir.path().join("new.mp3")),
        play: false,
        srt: None,
        vtt: None,
        use_api_key: false,
    };
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        let req = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/v1/tts");
        req.respond(Response::empty(402)).unwrap();
        assert!(
            server
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let error = generate(
        &client,
        &base,
        "test",
        &args,
        None,
        AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap(),
    )
    .unwrap_err();
    assert_eq!(error.downcast_ref::<crate::Failure>().unwrap().1, 4);
    assert!(!args.output.as_ref().unwrap().exists());
    worker.join().unwrap();
}

#[test]
fn headless_balance_and_tts_use_the_team_key() {
    let dir = tempfile::tempdir().unwrap();
    let args = Tts {
        action: None,
        options: Default::default(),
        text: Some("hello".into()),
        file: None,
        stdin: false,
        model: "s2-pro".into(),
        latency: "balanced".into(),
        voice: None,
        timestamps: false,
        live: false,
        dictionaries: vec![],
        output: Some(dir.path().join("headless.mp3")),
        play: false,
        srt: None,
        vtt: None,
        use_api_key: true,
    };
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        for (method, path, response) in [
            (
                "GET",
                "/apikey/self",
                br#"{"team_id":"team-a","key_type":"scoped","effective_scopes":["billing:read"]}"#
                    .as_slice(),
            ),
            (
                "GET",
                "/wallet/self/api-credit?team_id=team-a",
                br#"{"user_id":"user-b","available_credit":"0.125000"}"#.as_slice(),
            ),
            ("POST", "/v1/tts", TONE),
        ] {
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.method().as_str(), method);
            assert_eq!(req.url(), path);
            crate::assert_api_agent(&req);
            assert!(req.headers().iter().any(
                |h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer fixture-key"
            ));
            if path == "/v1/tts" {
                assert!(
                    req.headers()
                        .iter()
                        .any(|h| h.field.equiv("model") && h.value.as_str() == "s2-pro")
                );
                let data: Value = serde_json::from_reader(req.as_reader()).unwrap();
                assert_eq!(
                    data,
                    json!({"text":"hello", "format":"mp3", "latency":"balanced"})
                );
            }
            req.respond(Response::from_data(response)).unwrap();
        }
    });
    let client = auth::http().unwrap();
    let credential = Credential::ApiKey("fixture-key".into(), None);
    let balance = fetch_balance(&client, &base, &credential).unwrap();
    assert_eq!(
        (
            balance.team_id.as_str(),
            balance.available_credit.as_str(),
            balance.currency.as_str()
        ),
        ("team-a", "0.125000", "USD")
    );
    generate(
        &client,
        &base,
        "fixture-key",
        &args,
        None,
        AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap(),
    )
    .unwrap();
    assert_eq!(std::fs::read(args.output.unwrap()).unwrap(), TONE);
    worker.join().unwrap();
}

#[test]
fn rejected_api_key_fails_without_switching_accounts() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        let req = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/apikey/self");
        req.respond(Response::empty(401)).unwrap();
        assert!(
            server
                .recv_timeout(Duration::from_millis(100))
                .unwrap()
                .is_none()
        );
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let result = fetch_balance(
        &client,
        &base,
        &Credential::ApiKey("fixture-secret".into(), None),
    );
    let error = result.err().unwrap();
    assert_eq!(error.downcast_ref::<crate::Failure>().unwrap().3, Some(401));
    assert!(!error.to_string().contains("fixture-secret"));
    worker.join().unwrap();
}

#[test]
fn balance_with_known_device_team_id_skips_apikey_self() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        let req = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/wallet/self/api-credit?team_id=team-known");
        req.respond(Response::from_string(r#"{"available_credit":"4.20"}"#))
            .unwrap();
    });
    let client = Client::builder().no_proxy().build().unwrap();
    let balance = fetch_balance(
        &client,
        &base,
        &Credential::ApiKey("fixture-key".into(), Some("team-known".into())),
    )
    .unwrap();
    assert_eq!(balance.team_id, "team-known");
    assert_eq!(balance.available_credit, "4.20");
    worker.join().unwrap();
}

fn gated_playback(native: bool) {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::mpsc,
    };
    use symphonia::core::audio::AudioBufferRef;
    struct Witness {
        started: Option<mpsc::Sender<()>>,
        native: Option<Box<dyn playback::Player>>,
        frames: usize,
    }
    impl playback::Player for Witness {
        fn frame(&mut self, bytes: &[u8], decoded: AudioBufferRef<'_>) -> Result<()> {
            assert!(decoded.frames() > 0);
            if let Some(native) = &mut self.native {
                native.frame(bytes, decoded)?;
            }
            self.frames += 1;
            if self.frames == 4 {
                // The hardware check waits for the device to consume these samples before allowing EOF.
                if let Some(native) = &mut self.native {
                    native.finish()?;
                }
                self.started.take().unwrap().send(()).unwrap();
            }
            Ok(())
        }
        fn finish(&mut self) -> Result<()> {
            assert!(self.started.is_none());
            if let Some(native) = &mut self.native {
                native.finish()?;
            }
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preview.mp3");
    let args = Tts {
        action: None,
        options: Default::default(),
        text: Some("hello".into()),
        file: None,
        stdin: false,
        output: Some(path.clone()),
        model: "s3-pro".into(),
        latency: "balanced".into(),
        voice: Some("fixture-voice".into()),
        timestamps: false,
        live: false,
        dictionaries: vec![],
        play: true,
        srt: None,
        vtt: None,
        use_api_key: true,
    };
    let (signal, arrived) = mpsc::channel();
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.local_addr().unwrap());
    let before_commit = path.clone();
    let worker = thread::spawn(move || {
        let (mut socket, _) = server.accept().unwrap();
        let mut input = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line, "POST /v1/tts HTTP/1.1\r\n");
        let mut content_length = 0;
        loop {
            line.clear();
            input.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; content_length];
        input.read_exact(&mut body).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["reference_id"],
            "fixture-voice"
        );
        let first = TONE.repeat(8);
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",first.len()+TONE.len()).unwrap();
        socket.write_all(&first).unwrap();
        socket.flush().unwrap();
        arrived
            .recv_timeout(Duration::from_secs(5))
            .expect("Playback must start before the final chunk");
        assert!(!before_commit.exists());
        socket.write_all(TONE).unwrap();
        server.set_nonblocking(true).unwrap();
        assert_eq!(
            server.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    });
    let interrupt = Interrupt::default();
    let sink = AudioOutput::prepare(&args, interrupt, false, |i| {
        Ok(Box::new(Witness {
            started: Some(signal),
            frames: 0,
            native: if native {
                Some(playback::open(i)?)
            } else {
                None
            },
        }))
    })
    .unwrap();
    let stats = generate(
        &Client::builder().no_proxy().build().unwrap(),
        &base,
        "fixture-key",
        &args,
        None,
        sink,
    )
    .unwrap();
    worker.join().unwrap();
    assert!(stats.ticket_ms.is_none());
    assert!(stats.response_headers_ms <= stats.stream.first_byte_ms);
    let stats = stats.stream;
    assert!(
        stats.first_byte_ms <= stats.first_frame_ms && stats.first_frame_ms <= stats.receive_ms
    );
    assert!(stats.ttfa_ms.unwrap() >= stats.setup_ms + stats.first_frame_ms);
    assert_eq!(stats.bytes, 9 * TONE.len() as u64);
    assert_eq!(std::fs::read(&path).unwrap(), TONE.repeat(9));
}

#[test]
fn synthesis_plays_before_final_http_chunk_and_saves_the_same_audio() {
    gated_playback(false);
}

#[cfg(any(target_os = "macos", windows))]
#[test]
#[ignore = "requires a real audio output device"]
fn device_consumes_samples_before_final_http_chunk() {
    gated_playback(true);
}

#[test]
fn timestamped_sse_commits_only_after_a_clean_stream() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    for complete in [true, false] {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("test.mp3");
        let args = Tts {
            action: None,
            options: Default::default(),
            text: Some("test".into()),
            file: None,
            stdin: false,
            timestamps: true,
            live: false,
            model: "s3-pro".into(),
            latency: "balanced".into(),
            voice: None,
            dictionaries: vec![],
            output: Some(path.clone()),
            play: false,
            srt: None,
            vtt: None,
            use_api_key: true,
        };
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), "/v1/tts/stream/with-timestamp");
            let event = json!({"audio_base64":STANDARD.encode(TONE),"chunk_seq":0,"chunk_audio_offset_sec":0,"alignment":null});
            let mut data = format!("data: {event}\n\n");
            if !complete {
                data.push_str("data: {");
            }
            req.respond(
                Response::from_string(data).with_header(
                    tiny_http::Header::from_bytes(
                        "Content-Type",
                        "text/event-stream; charset=UTF-8",
                    )
                    .unwrap(),
                ),
            )
            .unwrap();
        });
        let result = generate(
            &Client::builder().no_proxy().build().unwrap(),
            &base,
            "fixture",
            &args,
            None,
            AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap(),
        );
        worker.join().unwrap();
        if complete {
            assert!(result.unwrap().stream.duration_seconds > 0.);
            assert_eq!(std::fs::read(path).unwrap(), TONE);
        } else {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("Incomplete SSE event")
            );
            assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
        }
    }
}

#[test]
fn paid_errors_preserve_diagnostics_and_never_resubmit() {
    use clap::Parser;
    use tiny_http::Header;
    let client = Client::builder().no_proxy().build().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (status, timestamps) in [
        (429, false),
        (503, false),
        (408, false),
        (429, true),
        (503, true),
    ] {
        let crate::Command::Tts(mut args) = crate::Cli::try_parse_from(["fa", "tts", "test"])
            .unwrap()
            .command
        else {
            unreachable!()
        };
        let path = dir.path().join("take.mp3");
        args.output = Some(path.clone());
        args.timestamps = timestamps;
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            let mut reply = Response::empty(status);
            for (key, value) in [
                ("Retry-After", "30"),
                ("x-request-id", "fixture-35"),
                ("x-fish-error-code", "test_limit"),
            ] {
                reply.add_header(Header::from_bytes(key, value).unwrap());
            }
            req.respond(reply).unwrap();
            assert!(
                server
                    .recv_timeout(Duration::from_millis(80))
                    .unwrap()
                    .is_none()
            );
        });
        let output =
            AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap();
        let error = generate(&client, &base, "fixture", &args, None, output).unwrap_err();
        worker.join().unwrap();
        let (exit, msg) = crate::format_failure(&error, true);
        assert_eq!(exit, 1, "{msg}");
        let result: Value = serde_json::from_str(&msg).unwrap();
        let detail = &result["error"];
        assert_eq!(detail["retryable"], false);
        assert_eq!(detail["http_status"], status);
        assert_eq!(detail["request_id"], "fixture-35");
        assert_eq!(detail["upstream_code"], "test_limit");
        assert_eq!(detail["retry_after"], "30");
        if !timestamps {
            assert_eq!(detail["code"], "synthesis_unconfirmed");
        }
        let (_, text) = crate::format_failure(&error, false);
        assert!(
            text.contains(&status.to_string())
                && text.contains("Retry-After: 30")
                && text.contains("fixture-35")
        );
        assert!(!path.exists());
    }
    let err = synthesis_error(failure("connection_failed", 5, "disconnected"));
    let (exit, response) = crate::format_failure(&err, true);
    let data: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(exit, 1);
    assert!(data["error"]["http_status"].is_null());
    assert!(data["error"].get("retry_after").is_none());
    assert_eq!(data["error"]["retryable"], false);
}

#[test]
fn synthesis_settings_preserve_intent_without_copying_references() {
    use clap::Parser;
    let settings = |extra: &[&str]| {
        let crate::Command::Tts(args) =
            crate::Cli::try_parse_from(["fa", "tts", "private script"].iter().chain(extra))
                .unwrap()
                .command
        else {
            unreachable!()
        };
        let mut data = json!({});
        args.options
            .add_receipt_settings(&mut data, args.voice.as_deref());
        let displayed = args.options.preview_voice(args.voice.as_deref());
        assert_eq!(
            displayed,
            match data["voice_source"].as_str().unwrap() {
                "inline" => Some("inline-reference"),
                "voice_id" => args.voice.as_deref(),
                _ => None,
            }
        );
        assert!(!data.to_string().contains("private"));
        data
    };
    assert_eq!(
        settings(&[]),
        json!({"voice_id":null,"voice_source":"service_default","speed":null})
    );
    let voice = settings(&[
        "--voice",
        "demo",
        "--speed",
        "1.25",
        "--language",
        " zh ",
        "--volume",
        "0",
        "--normalize",
        "false",
    ]);
    assert_eq!(
        voice,
        json!({"voice_id":"demo","voice_source":"voice_id","speed":1.25,"language":"zh","volume":0.0,"normalize":false})
    );
    let inline = settings(&[
        "--reference-audio",
        "private.wav",
        "--reference-text",
        "private sample",
    ]);
    assert_eq!(
        inline,
        json!({"voice_id":null,"voice_source":"inline","speed":null})
    );
}

#[test]
fn tts_finalizes_wav_with_metadata_before_data() {
    use crate::media::test_wav::tagged;
    use clap::Parser;
    let dir = tempfile::tempdir().unwrap();
    let crate::Command::Tts(mut args) =
        crate::Cli::try_parse_from(["fa", "tts", "Hello there.", "--format", "wav"])
            .unwrap()
            .command
    else {
        unreachable!()
    };
    let output = dir.path().join("recording.wav");
    args.output = Some(output.clone());
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        let mut req = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/v1/tts");
        let data: Value = serde_json::from_reader(req.as_reader()).unwrap();
        assert_eq!(data["format"], "wav");
        req.respond(Response::from_data(tagged(true))).unwrap();
    });
    let client = Client::builder().no_proxy().build().unwrap();
    generate(
        &client,
        &base,
        "fixture",
        &args,
        None,
        AudioOutput::prepare(&args, Interrupt::default(), false, playback::open).unwrap(),
    )
    .unwrap();
    worker.join().unwrap();
    assert_eq!(std::fs::read(output).unwrap(), tagged(false));
}
