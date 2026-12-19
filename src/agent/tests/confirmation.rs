use super::*;

const START: &[&str] = &[
    "call",
    "start",
    "--agent",
    "demo",
    "--from-number-id",
    "line",
    "--to",
    "+12025550123",
];
const CALL: &str = r#"{"agent_id":"demo","phone_number_id":"line","to_number":"+12025550123","metadata":{"note":"private"}}"#;

fn run_as(
    server: &Server,
    args: &[&str],
    terminal: bool,
    ask: impl FnOnce(&str) -> Result<String>,
) -> Result<Output> {
    let parsed = commands(Command::new("agent").arg(flag("json").global(true)))
        .try_get_matches_from(std::iter::once("agent").chain(args.iter().copied()))?;
    let (name, m) = phone::resolve(&parsed)?;
    confirm::preflight(name, m, terminal)?;
    let op = operations().iter().find(|op| op.command == name);
    let mut api = local(server);
    api.team_id = Some("team-1".into());
    dispatch_with_prompt(&api, name, m, op, ask)
}

fn receive(server: &Server, method: &str, path: &str) -> tiny_http::Request {
    let req = server
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(req.method().as_str(), method);
    assert_eq!(req.url(), path);
    req
}

#[test]
fn default_no_eof_and_interrupted_prompts_never_submit() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("call.json");
    fs::write(&file, CALL).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    for args in [
        &["publish", "demo", "--summary", "--json"][..],
        START,
        &["create-phone-call", "--body", file.to_str().unwrap()],
    ] {
        for line in ["\n", "N\n", "no\n", "y", "", "anything\n"] {
            let err = run_as(&server, args, true, |question| {
                assert!(question.ends_with("[y/N] "));
                assert!(question.contains("team-1") && question.contains("demo"));
                assert!(!question.contains("private"));
                if args[0] == "publish" {
                    assert!(question.contains("New sessions"));
                } else {
                    assert!(
                        question.contains("billable")
                            && question.contains("line")
                            && question.contains("+12025550123")
                    );
                }
                Ok(line.into())
            })
            .err()
            .unwrap();
            assert_eq!(err.to_string(), "Cancelled.");
        }
        assert!(
            run_as(&server, args, true, |_| Err(io::Error::from(
                io::ErrorKind::Interrupted
            )
            .into()))
            .is_err()
        );
    }
    for args in [
        &["publish", "demo", "--body", "-"][..],
        &["create-phone-call", "--body", "-"],
    ] {
        assert!(
            run_as(&server, args, true, |_| panic!(
                "stdin is reserved for JSON"
            ))
            .is_err()
        );
    }
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn approves_only_the_snapshot_shown_and_sends_it_once() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("review.json");
    let path = file.to_str().unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let publish = json!({"expected_config_hash":"tested","config":{"prompt":"private"}});
    let receipt = json!({"version_number":2,"is_live":true,"created":true,"config_hash":"updated","config":"private"});
    for (args, body, url, reply) in [
        (
            vec!["publish", "demo", "--summary", "--body", path, "--json"],
            publish,
            "/v1/agent/agents/demo/publish",
            receipt,
        ),
        (
            vec![
                "create-phone-call",
                "--body",
                path,
                "--json",
                "--idempotency-key",
                "unique",
            ],
            serde_json::from_str(CALL).unwrap(),
            "/v1/agent/phone-calls",
            json!({"session_id":"placed"}),
        ),
    ] {
        fs::write(&file, body.to_string()).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut request = receive(&server, "POST", url);
                if args[0] != "publish" {
                    let keys: Vec<_> = request
                        .headers()
                        .iter()
                        .filter(|h| h.field.equiv("Idempotency-Key"))
                        .map(|h| h.value.as_str())
                        .collect();
                    assert_eq!(keys, ["unique"]);
                }
                assert_eq!(
                    serde_json::from_reader::<_, Value>(request.as_reader()).unwrap(),
                    body
                );
                request
                    .respond(Reply::from_string(reply.to_string()))
                    .unwrap();
            });
            let result = run_as(&server, &args, true, |question| {
                assert!(question.contains("demo") && !question.contains("private"));
                if args[0] == "publish" {
                    assert!(question.contains("tested") && question.contains("updates the draft"));
                } else {
                    assert!(question.contains("line") && question.contains("+12025550123"));
                }
                fs::write(&file, "{}").unwrap();
                Ok("Yes\r\n".into())
            })
            .unwrap();
            assert!(result.data.get("config").is_none());
            assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
        });
        assert!(server.try_recv().unwrap().is_none());
    }
}

#[test]
fn delete_only_accepts_the_exact_current_name() {
    let server = Server::http("127.0.0.1:0").unwrap();
    for typed in [
        "\n",
        "yes\n",
        "客服\n",
        "客服 Alpha",
        "客服 Alpha \n",
        "客服 Alpha\r\n",
    ] {
        let exact = typed == "客服 Alpha\r\n";
        thread::scope(|scope| {
            scope.spawn(|| {
                let path = "/v1/agent/agents/demo";
                receive(&server, "GET", path)
                    .respond(Reply::from_string(
                        r#"{"agent_id":"demo","name":"客服 Alpha"}"#,
                    ))
                    .unwrap();
                if exact {
                    receive(&server, "DELETE", path)
                        .respond(Reply::empty(204))
                        .unwrap();
                }
            });
            let result = run_as(&server, &["delete", "demo"], true, |question| {
                assert!(question.contains("客服 Alpha") && question.contains("demo"));
                Ok(typed.into())
            });
            assert_eq!(result.is_ok(), exact);
        });
        assert!(server.try_recv().unwrap().is_none());
    }
}

#[test]
fn invalid_targets_and_empty_keys_never_dial_even_with_yes() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("call.json");
    let path = file.to_str().unwrap();
    for body in [
        "{}".to_owned(),
        CALL.replace("demo", " "),
        CALL.replace("line", r"\u001b"),
        CALL.replace("+12025550123", "bad"),
    ] {
        fs::write(&file, body).unwrap();
        let err = run_as(
            &server,
            &["create-phone-call", "--body", path, "--yes"],
            false,
            |_| panic!(),
        )
        .err()
        .unwrap();
        assert_eq!(crate::format_failure(&err, true).0, 2);
    }
    let args = [START, &["--yes", "--idempotency-key", " "]].concat();
    assert!(run_as(&server, &args, false, |_| panic!()).is_err());
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn ambiguous_call_preserves_the_generated_key_without_another_attempt() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("call.json");
    fs::write(&file, CALL).unwrap();
    for (status, body) in [(503, "{}"), (201, "{")] {
        thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let request = receive(&server, "POST", "/v1/agent/phone-calls");
                let key = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Idempotency-Key"))
                    .unwrap()
                    .value
                    .to_string();
                assert!(key.starts_with("fa-"));
                request
                    .respond(Reply::from_string(body).with_status_code(status))
                    .unwrap();
                key
            });
            let err = run_as(
                &server,
                &[
                    "create-phone-call",
                    "--body",
                    file.to_str().unwrap(),
                    "--yes",
                    "--json",
                ],
                false,
                |_| panic!(),
            )
            .err()
            .unwrap();
            let (code, json) = crate::format_failure(&err, true);
            let error: Value = serde_json::from_str(&json).unwrap();
            assert_eq!(code, 1);
            assert_eq!(error["error"]["code"], "outcome_unconfirmed");
            assert_eq!(error["error"]["retryable"], false);
            assert!(json.contains(&writer.join().unwrap()));
        });
        assert!(server.try_recv().unwrap().is_none());
    }
}
