use super::*;
use crate::Failure;
use std::{fs, fs::OpenOptions, thread};

fn fixture_grant() -> String {
    json!({"scope":USE,"token_type":"Bearer","access_token":"fixture-access","refresh_token":"fixture-refresh","expires_in":3600}).to_string()
}
fn launch_callback(url: &Url, result: &str) -> Result<()> {
    let params: HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["code_challenge_method"], "S256");
    let mut callback = Url::parse(&params["redirect_uri"])?;
    callback.query_pairs_mut().extend_pairs([
        ("state", params["state"].as_ref()),
        ("iss", ISSUER),
        if result == "ok" {
            ("code", "fixture-code")
        } else {
            ("error", "access_denied")
        },
    ]);
    thread::spawn(move || {
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(callback)
            .send()
            .unwrap()
    });
    Ok(())
}
#[test]
fn browser_exchange_sends_the_pkce_verifier() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", server.server_addr());
    let exchange = thread::spawn(move || {
        let mut req = server
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/oauth/token");
        crate::assert_api_agent(&req);
        let mut body = String::new();
        req.as_reader().read_to_string(&mut body).unwrap();
        let params: HashMap<_, _> = url::form_urlencoded::parse(body.as_bytes()).collect();
        assert_eq!(params["code"], "fixture-code");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(params["code_verifier"].as_bytes()));
        req.respond(tiny_http::Response::from_string(fixture_grant()))
            .unwrap();
        challenge
    });
    let mut challenge = String::new();
    let creds = browser_grant(
        &http().unwrap(),
        &issuer,
        USE,
        Duration::from_secs(5),
        "00000000000000000000000000000000",
        None,
        |url| {
            challenge = url
                .query_pairs()
                .find(|(k, _)| k == "code_challenge")
                .unwrap()
                .1
                .into_owned();
            launch_callback(url, "ok")
        },
    )
    .unwrap();
    assert_eq!(challenge, exchange.join().unwrap());
    assert_eq!(creds.refresh_token, "fixture-refresh");
}
#[test]
fn declined_and_timed_out_logins_are_distinct() {
    for (wait, decline, code) in [
        (Duration::from_secs(5), true, "authorization_denied"),
        (Duration::ZERO, false, "login_timeout"),
    ] {
        let result = browser_grant(
            &http().unwrap(),
            ISSUER,
            USE,
            wait,
            "00000000000000000000000000000000",
            None,
            |url| {
                if decline {
                    launch_callback(url, "deny")
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(
            result.err().unwrap().downcast_ref::<Failure>().unwrap().0,
            code
        );
    }
}
#[test]
fn callback_must_match_the_pending_request() {
    let path = format!("/oauth/callback?state=active&iss={ISSUER}&code=value");
    for (target, host) in [
        (path.replace("active", "other"), "localhost"),
        (path.replace(ISSUER, "wrong"), "localhost"),
        (format!("{path}&code=second"), "localhost"),
        (path.clone(), "other"),
    ] {
        assert!(matches!(
            callback(&target, Some(host), "localhost", "active"),
            Callback::Invalid
        ));
    }
}
#[test]
fn concurrent_status_requests_rotate_only_once() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", server.server_addr());
    let responder = thread::spawn(move || {
        for path in ["/oauth/token", "/oauth/cli/session", "/oauth/cli/session"] {
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), path);
            let body = if path == "/oauth/token" {
                let mut form = String::new();
                req.as_reader().read_to_string(&mut form).unwrap();
                assert!(
                    form.contains("refresh_token=old") && form.contains("grant_type=refresh_token")
                );
                fixture_grant()
            } else {
                assert!(req.headers().iter().any(|h| h.field.equiv("Authorization")
                    && h.value.as_str() == "Bearer fixture-access"));
                json!({"email":"user@example.invalid","team_id":"fixture-team","team_name":"Fixture","user_id":"fixture-user"}).to_string()
            };
            req.respond(tiny_http::Response::from_string(body)).unwrap();
        }
    });
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".fishaudio");
    Session::open(&dir)
        .unwrap()
        .save(&Credentials {
            device: None,
            scope: USE.into(),
            access_token: "expired".into(),
            refresh_token: "old".into(),
            expires_at: 0,
        })
        .unwrap();
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let client = Client::builder().no_proxy().build().unwrap();
                let result = identity(
                    &client,
                    &issuer,
                    &current_credentials(&client, &issuer, &dir).unwrap(),
                )
                .unwrap();
                assert_eq!(result.team_id, "fixture-team");
            });
        }
    });
    responder.join().unwrap();
    assert_eq!(
        Session::open(&dir)
            .unwrap()
            .read()
            .unwrap()
            .unwrap()
            .refresh_token,
        "fixture-refresh"
    );
}
#[test]
fn file_session_persists_logs_out_and_redacts_invalid_data() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".fishaudio");
    let store = Session::open(&dir).unwrap();
    assert!(store.read().unwrap().is_none());
    store
        .save(&Credentials {
            device: None,
            scope: USE.into(),
            access_token: "fixture-access".into(),
            refresh_token: "fixture-refresh".into(),
            expires_at: 1,
        })
        .unwrap();
    drop(store);
    let store = Session::open(&dir).unwrap();
    assert_eq!(
        store.read().unwrap().unwrap().refresh_token,
        "fixture-refresh"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("auth.json");
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(store.read().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(path, "fixture-secret").unwrap();
        let msg = store.read().err().unwrap().to_string();
        assert!(msg.contains("unreadable") && !msg.contains("fixture-secret"));
    }
    #[cfg(windows)]
    {
        let encrypted = fs::read(dir.join("auth.bin")).unwrap();
        assert!(
            !encrypted
                .windows(b"fixture-refresh".len())
                .any(|w| w == b"fixture-refresh")
        );
    }
    store.remove().unwrap();
    store.remove().unwrap();
    assert!(store.read().unwrap().is_none());
}

#[test]
fn independent_processes_share_the_session_lock() {
    const TEST_DIR: &str = "FISH_AUDIO_TEST_LOCK_DIR";
    if let Some(dir) = std::env::var_os(TEST_DIR) {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(std::path::Path::new(&dir).join("session.lock"))
            .unwrap();
        let attempt = fs2::FileExt::try_lock_exclusive(&file);
        if std::env::var_os("FISH_AUDIO_TEST_LOCK_HELD").is_some() {
            assert_eq!(
                attempt.unwrap_err().raw_os_error(),
                fs2::lock_contended_error().raw_os_error()
            );
        } else {
            attempt.unwrap();
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let session_dir = dir.path().join(".fishaudio");
    let child = |held: bool| {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "auth::tests::independent_processes_share_the_session_lock",
        ])
        .env(TEST_DIR, &session_dir)
        .env_remove("FISH_AUDIO_TEST_LOCK_HELD");
        if held {
            cmd.env("FISH_AUDIO_TEST_LOCK_HELD", "1");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    };
    let guard = Session::open(&session_dir).unwrap();
    child(true);
    drop(guard);
    child(false);
}

#[cfg(unix)]
#[test]
fn shared_or_symlinked_session_directory_is_rejected() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".fishaudio");
    let shared = home.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Session::open(&shared).is_err());
    symlink(&shared, &dir).unwrap();
    assert!(Session::open(&dir).is_err());
    assert!(fs::read_dir(shared).unwrap().next().is_none());
}

#[test]
fn exchange_distinguishes_transport_errors_after_browser_approval() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    let client = Client::builder()
        .no_proxy()
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let params = [
        ("grant_type", "authorization_code"),
        ("code", "private-fixture-code"),
    ];
    for (expected, partial_response) in [("token_timeout", false), ("token_response_lost", true)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        // Keep the listener open to detect any second POST, even if the first response was lost.
        let (finished, release) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&mut socket);
            let mut length = None;
            for line in input.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some((name, n)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(n.trim().parse::<usize>().unwrap());
                }
            }
            input.read_exact(&mut vec![0; length.unwrap()]).unwrap();
            if partial_response {
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
                    .unwrap();
                socket.shutdown(std::net::Shutdown::Both).unwrap();
            }
            release.recv_timeout(Duration::from_secs(5)).unwrap();
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        });
        let error = request_grant(&client, &issuer, &params, Duration::from_millis(500))
            .err()
            .unwrap();
        finished.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(
            error.downcast_ref::<Failure>().unwrap().0,
            expected,
            "{error}"
        );
        assert!(error.to_string().contains("Browser approval received"));
        assert!(!error.to_string().contains("private-fixture-code"));
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    // Winsock can take several seconds to report a refused connection, including the retry.
    let err = request_grant(&client, &issuer, &params, Duration::from_secs(30))
        .err()
        .unwrap();
    assert_eq!(
        err.downcast_ref::<Failure>().unwrap().0,
        "token_connect_failed"
    );
}

#[test]
fn team_modes_and_legacy_sessions_preserve_their_granted_access() {
    const LEGACY_TTS: &str = "cli:spend-team-api-credit-on-tts";
    assert!(allows(USE, READ, None) && allows(USE, USE, None));
    assert!(allows(READ, READ, None) && !allows(READ, USE, Some(LEGACY_TTS)));
    assert!(allows(LEGACY_BALANCE, READ, Some(LEGACY_BALANCE)));
    assert!(!allows(LEGACY_BALANCE, READ, Some(LEGACY_TOP_UP)));
    assert!(!allows(LEGACY_TTS, USE, None));
}

#[test]
fn device_receipt_binds_reuse_to_the_same_team_and_redacts_secrets() {
    let fixture = |team: &str, mode: &str, secret: Option<&str>| {
        serde_json::from_value::<Device>(
        json!({"mode":mode,"expires_at":4102444800u64,"team_id":team,"key_id":"id-a","scopes":["tts:write"],"api_key":secret,"revocation_token":"test-revocation-secret"})
    ).unwrap()
    };
    let previous = fixture("team-a", "issued", Some("sk-fish-test-a"));
    let identity = Identity {
        user_id: "u".into(),
        email: "u@example.invalid".into(),
        team_id: "team-a".into(),
        team_name: "A".into(),
    };
    let mut creds = Credentials {
        device: Some(fixture("team-a", "reuse", None)),
        scope: USE.into(),
        access_token: "oauth".into(),
        refresh_token: "refresh".into(),
        expires_at: 1000,
    };
    validate_device(&mut creds, "team-a", Some(&previous)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Session::open(&dir.path().join(".fishaudio")).unwrap();
    let id = store.installation_id().unwrap();
    store.save(&creds).unwrap();
    let stored = store.read().unwrap().unwrap().device.unwrap();
    assert_eq!(stored.api_key.as_deref(), Some("sk-fish-test-a"));
    let output = identity.output(Some(&stored));
    for secret in ["sk-fish-test-a", "test-revocation-secret"] {
        assert!(!output.data.to_string().contains(secret) && !output.human.contains(secret));
    }
    store.record_pending_revocation(&stored).unwrap();
    store.remove().unwrap();
    assert_eq!(id, store.installation_id().unwrap());
    let recovery =
        fs::read_to_string(dir.path().join(".fishaudio/pending-revocations.json")).unwrap();
    assert!(!recovery.contains("secret") && !recovery.contains("sk-fish-"));
    creds.device = Some(fixture("team-b", "reuse", None));
    assert!(validate_device(&mut creds, "team-b", Some(&previous)).is_err());
}

#[test]
fn diagnostics_extract_422_headers_redact_keys_and_preserve_invalid_grant() {
    let sanitized =
        crate::sanitize_diagnostic("leak sk-fish-secret123_abc and ek-fish-ephem999\x1b[31m\nnext");
    assert!(!sanitized.contains("sk-fish-secret123_abc"));
    assert!(!sanitized.contains("ek-fish-ephem999"));
    assert_eq!(sanitized, "leak [redacted] and [redacted] [31m next");

    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let worker = thread::spawn(move || {
        // 1) 422 FastAPI validation detail + headers
        let r1 = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let mut res1 = tiny_http::Response::from_string(
            r#"{"detail":[{"loc":["body","name"],"msg":"Field required"}]}"#,
        )
        .with_status_code(422);
        res1.add_header(Header::from_bytes("x-request-id", "req-422-abc").unwrap());
        res1.add_header(Header::from_bytes("x-fish-error-code", "validation_error").unwrap());
        r1.respond(res1).unwrap();

        // 2) 403 with required scope
        let r2 = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let mut res2 = tiny_http::Response::from_string(r#"{"message":"Missing permission"}"#)
            .with_status_code(403);
        res2.add_header(Header::from_bytes("x-fish-required-scope", "agents:write").unwrap());
        r2.respond(res2).unwrap();

        // 3) 400 OAuth invalid_grant -> login_required
        let r3 = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        r3.respond(
            tiny_http::Response::from_string(r#"{"error":"invalid_grant"}"#).with_status_code(400),
        )
        .unwrap();

        // 4) 503 with Retry-After in send_once
        let r4 = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        let mut res4 = tiny_http::Response::from_string(r#"{"message":"Upstream busy"}"#)
            .with_status_code(503);
        res4.add_header(Header::from_bytes("retry-after", "12").unwrap());
        res4.add_header(Header::from_bytes("x-request-id", "req-503").unwrap());
        r4.respond(res4).unwrap();
    });
    let client = Client::builder().no_proxy().build().unwrap();

    let e1 = checked(client.get(format!("{base}/v1")).send(), "Create agent").unwrap_err();
    let f1 = e1.downcast_ref::<Failure>().unwrap();
    assert_eq!(f1.3, Some(422));
    assert_eq!(f1.4.as_deref(), Some("req-422-abc"));
    assert_eq!(f1.5.as_deref(), Some("validation_error"));
    assert!(f1.2.contains("body.name: Field required") && f1.2.contains("Request ID req-422-abc"));

    let e2 = checked(client.get(format!("{base}/v2")).send(), "Write").unwrap_err();
    let f2 = e2.downcast_ref::<Failure>().unwrap();
    assert_eq!(f2.0, "authorization_failed");
    assert!(f2.2.contains("Required scope: agents:write"));

    let e3 = checked(client.get(format!("{base}/v3")).send(), "Token").unwrap_err();
    let f3 = e3.downcast_ref::<Failure>().unwrap();
    assert_eq!(f3.0, "login_required");
    assert_eq!(f3.1, 3);

    let e4 = send_once(
        client.post(format!("{base}/v4")),
        "Submit",
        "Check before retrying.",
    )
    .unwrap_err();
    let f4 = e4.downcast_ref::<Failure>().unwrap();
    assert_eq!(f4.0, "outcome_unconfirmed");
    assert_eq!(f4.4.as_deref(), Some("req-503"));
    assert!(f4.2.contains("Upstream busy") && f4.2.contains("Retry-After: 12"));

    worker.join().unwrap();
}
