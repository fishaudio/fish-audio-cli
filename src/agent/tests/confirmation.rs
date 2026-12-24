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

fn team_lookup(server: &Server) {
    let mut team = destination();
    team["team_id"] = json!("team-1");
    receive(server, "GET", "/apikey/self?include_agent_context=true")
        .respond(Reply::from_string(team.to_string()))
        .unwrap();
}

#[test]
fn session_preview_and_refusals_never_post() {
    let server = Server::http("127.0.0.1:0").unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..5 {
                team_lookup(&server);
            }
        });
        let out = run_as(
            &server,
            &["sessions", "delete", "a", "b", "a", "--dry-run", "--json"],
            false,
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(out.data["session_ids"], json!(["a", "b"]));
        assert_eq!(out.data["team_id"], "team-1");
        assert_eq!(out.data["agent_workspace_id"], "b");
        assert_eq!(out.data["dry_run"], true);
        assert_eq!(out.data["scope"], "team");

        for line in ["\n", "n\n", ""] {
            let err = run_as(&server, &["delete-agent-sessions", "a"], true, |q| {
                assert!(q.contains("team-1") && q.contains("recordings") && q.ends_with("[y/N] "));
                Ok(line.into())
            })
            .err()
            .unwrap();
            assert_eq!(err.to_string(), "Cancelled.");
        }
        let err = run_as(
            &server,
            &["sessions", "delete", "a", "--yes", "--team-id", "other"],
            false,
            |_| panic!(),
        )
        .err()
        .unwrap();
        assert!(err.to_string().contains("Team mismatch"));
    });
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn session_confirmation_freezes_ids_and_reports_each_outcome() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("ids.json");
    fs::write(&file, r#"{"session_ids":["a","a","b","c","d"]}"#).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            team_lookup(&server);
            let mut r = receive(&server, "POST", "/v1/agent/sessions/delete");
            assert_eq!(
                serde_json::from_reader::<_, Value>(r.as_reader()).unwrap(),
                json!({"session_ids":["a","b","c","d"]})
            );
            r.respond(Reply::from_string(
                json!({"results":[
                    {"session_id":"a","outcome":"deleted"},
                    {"session_id":"b","outcome":"not_found"},
                    {"session_id":"c","outcome":"in_progress"},
                    {"session_id":"d","outcome":"failed"}
                ]})
                .to_string(),
            ))
            .unwrap();
        });
        let out = run_as(
            &server,
            &[
                "sessions",
                "delete",
                "--body",
                file.to_str().unwrap(),
                "--json",
            ],
            true,
            |q| {
                assert!(q.contains("4 unique") && q.contains("team-1"));
                fs::write(&file, r#"{"session_ids":["other"]}"#)?;
                Ok("yes\n".to_owned())
            },
        )
        .unwrap();
        assert_eq!(out.exit, 1);
        assert!(out.human.contains("in_progress") && out.human.contains("Do not replay"));
        assert_eq!(out.data["results"][3]["outcome"], "failed");
    });
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn session_deletion_rejects_invalid_batches_and_unconfirmed_outcomes() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("ids.json");
    for body in [
        json!({"session_ids":[]}),
        json!({"session_ids":[""]}),
        json!({"session_ids":["a\nb"]}),
        json!({"session_ids":[7]}),
        json!({"session_ids":["x".repeat(201)]}),
        json!({"session_ids":vec!["a";101]}),
        json!({"session_ids":["a"],"unexpected":true}),
    ] {
        fs::write(&file, body.to_string()).unwrap();
        assert!(
            run_as(
                &server,
                &[
                    "delete-agent-sessions",
                    "--body",
                    file.to_str().unwrap(),
                    "--yes"
                ],
                false,
                |_| panic!()
            )
            .is_err()
        );
    }
    assert!(server.try_recv().unwrap().is_none());
    let args = ["agent", "sessions", "delete", "a", "--yes"];
    for (status, data) in [
        (503, json!({})),
        (204, json!(null)),
        (200, json!({"results":[]})),
        (
            200,
            json!({"results":[{"session_id":"other","outcome":"deleted"}]}),
        ),
        (
            200,
            json!({"results":[{"session_id":"a","outcome":"deleted"},{"session_id":"a","outcome":"deleted"}]}),
        ),
    ] {
        let err = run_fixture(
            &args,
            &[("POST", "/v1/agent/sessions/delete", status, data)],
        )
        .err()
        .unwrap();
        assert_eq!(
            err.downcast_ref::<crate::Failure>().unwrap().0,
            "outcome_unconfirmed"
        );
    }
    for (outcome, code) in [("deleted", 0), ("new_outcome", 1)] {
        let out = run_fixture(
            &args,
            &[(
                "POST",
                "/v1/agent/sessions/delete",
                200,
                json!({"results":[{"session_id":"a","outcome":outcome}]}),
            )],
        )
        .unwrap();
        assert_eq!(out.exit, code);
        assert_eq!(out.data["results"][0]["outcome"], outcome);
    }
}

#[test]
fn full_batch_accepts_a_hundred_ids_and_deduplicates_before_posting() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let mut args = vec!["sessions", "delete", "--yes"];
    args.extend(["session"; 100]);
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut r = receive(&server, "POST", "/v1/agent/sessions/delete");
            assert_eq!(
                serde_json::from_reader::<_, Value>(r.as_reader()).unwrap(),
                json!({"session_ids":["session"]})
            );
            r.respond(Reply::from_string(
                r#"{"results":[{"session_id":"session","outcome":"deleted"}]}"#,
            ))
            .unwrap();
        });
        assert_eq!(run_as(&server, &args, false, |_| panic!()).unwrap().exit, 0);
    });
    args.push("one-too-many");
    assert!(run_as(&server, &args, false, |_| panic!()).is_err());
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn phone_purchase_and_release_prompts_explain_billing_and_cancel_without_submitting() {
    let temp = tempfile::tempdir().unwrap();
    let twilio_file = temp.path().join("twilio.json");
    let sip_file = temp.path().join("sip.json");
    fs::write(
        &twilio_file,
        r#"{"provider":"twilio","phone_number":"+12025550123"}"#,
    )
    .unwrap();
    fs::write(
        &sip_file,
        r#"{"provider":"sip","phone_number":"+12025550199"}"#,
    )
    .unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();

    // Grouped and advanced purchase/release commands cancel cleanly on default/no/EOF.
    for (args, expected_terms) in [
        (
            vec!["phone", "buy", "--number", "+12025550123"],
            vec!["full month", "upfront", "not refund", "SIP"],
        ),
        (
            vec![
                "purchase-or-import-phone-number",
                "--body",
                twilio_file.to_str().unwrap(),
            ],
            vec!["full month", "upfront", "not refund", "SIP"],
        ),
        (
            vec![
                "purchase-or-import-phone-number",
                "--body",
                sip_file.to_str().unwrap(),
            ],
            vec!["SIP", "no monthly rental fee"],
        ),
        (
            vec!["phone", "release", "pn_1"],
            vec!["Permanently release", "not refunded"],
        ),
        (
            vec!["release-phone-number", "pn_1"],
            vec!["Permanently release", "not refunded"],
        ),
    ] {
        for line in ["\n", "n\n", "no\n", ""] {
            let err = run_as(&server, &args, true, |question| {
                assert!(question.ends_with("[y/N] "), "{question}");
                assert!(question.contains("team-1"), "{question}");
                for term in &expected_terms {
                    assert!(question.contains(term), "{args:?}: {question}");
                }
                Ok(line.into())
            })
            .err()
            .unwrap();
            assert_eq!(err.to_string(), "Cancelled.");
        }
    }

    // Stdin body without --yes fails at preflight before consuming stdin.
    let err = run_as(
        &server,
        &["purchase-or-import-phone-number", "--body", "-"],
        true,
        |_| panic!("stdin is reserved for JSON"),
    )
    .err()
    .unwrap();
    assert_eq!(
        err.downcast_ref::<crate::Failure>().unwrap().0,
        "confirmation_required"
    );

    // Non-interactive buy/release (grouped and advanced) require --yes.
    for args in [
        vec!["phone", "buy", "--number", "+12025550123"],
        vec![
            "purchase-or-import-phone-number",
            "--body",
            twilio_file.to_str().unwrap(),
        ],
        vec!["phone", "release", "pn_1"],
        vec!["release-phone-number", "pn_1"],
    ] {
        let err = run_as(&server, &args, false, |_| panic!()).err().unwrap();
        assert_eq!(
            err.downcast_ref::<crate::Failure>().unwrap().0,
            "confirmation_required"
        );
    }
    assert!(server.try_recv().unwrap().is_none());

    // SIP import via grouped command works without --yes (no monthly rental fee) and rejects non-SIP.
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut req = receive(&server, "POST", "/v1/agent/phone-numbers");
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(body["provider"], "sip");
            req.respond(
                Reply::from_string(r#"{"phone_number_id":"pn_sip"}"#).with_status_code(201),
            )
            .unwrap();
        });
        let out = run_as(
            &server,
            &[
                "phone",
                "import",
                "--sip-config",
                sip_file.to_str().unwrap(),
            ],
            false,
            |_| panic!(),
        )
        .unwrap();
        assert_eq!(out.data["phone_number_id"], "pn_sip");
    });
    assert!(
        run_as(
            &server,
            &[
                "phone",
                "import",
                "--sip-config",
                twilio_file.to_str().unwrap()
            ],
            false,
            |_| panic!(),
        )
        .is_err()
    );
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn phone_purchase_errors_and_timeouts_do_not_retry_and_advise_listing_numbers() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let args = ["phone", "buy", "--number", "+12025550123", "--yes"];
    for (status, body, expected_code, expected_exit) in [
        (
            402,
            r#"{"message":"Insufficient credit"}"#,
            "insufficient_credit",
            4,
        ),
        (
            403,
            r#"{"message":"Phone number limit reached"}"#,
            "authorization_failed",
            3,
        ),
        (
            409,
            r#"{"message":"Number already exists"}"#,
            "request_failed",
            1,
        ),
        (
            504,
            r#"{"message":"Gateway timeout"}"#,
            "outcome_unconfirmed",
            1,
        ),
    ] {
        thread::scope(|scope| {
            scope.spawn(|| {
                let req = receive(&server, "POST", "/v1/agent/phone-numbers");
                req.respond(Reply::from_string(body).with_status_code(status))
                    .unwrap();
            });
            let err = run_as(&server, &args, false, |_| panic!()).err().unwrap();
            let (exit, raw) = crate::format_failure(&err, true);
            let parsed: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(exit, expected_exit, "status {status}");
            assert_eq!(parsed["error"]["code"], expected_code);
            assert_eq!(parsed["error"]["http_status"], status);
            assert_eq!(parsed["error"]["retryable"], false);
            if status == 504 {
                assert!(
                    parsed["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("fa agent phone list")
                );
            }
        });
        assert!(server.try_recv().unwrap().is_none());
    }
}
