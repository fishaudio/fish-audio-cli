use super::*;
use std::{collections::HashSet, fs, thread, time::Duration};
use tiny_http::{Response as Reply, Server};

fn local(server: &Server) -> Api {
    Api {
        client: Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        base: Url::parse(&format!("http://{}/", server.server_addr())).unwrap(),
        token: "fixture".into(),
        key: true,
        team_id: None,
    }
}

#[test]
fn every_named_operation_sends_its_declared_arguments() {
    let root = commands(Command::new("agent"));
    root.clone().debug_assert();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("fixture.json");
    std::fs::write(&file, br#"{"name":"wire fixture"}"#).unwrap();
    let path = file.to_str().unwrap();
    let call = json!({"agent_id":"demo","phone_number_id":"line","to_number":"+12025550123"});
    let call_file = temp.path().join("call.json");
    fs::write(&call_file, call.to_string()).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let mut seen = HashSet::new();
    thread::scope(|scope| {
        let reader = scope.spawn(|| {
            for op in operations() {
                if op.command == "delete" {
                    let lookup = server
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap()
                        .unwrap();
                    assert_eq!(lookup.method().as_str(), "GET");
                    assert_eq!(lookup.url(), "/v1/agent/agents/fixture-agent_id");
                    lookup
                        .respond(Reply::from_string(
                            r#"{"name":"客服 测试","agent_id":"fixture-agent_id"}"#,
                        ))
                        .unwrap();
                }
                let mut request = server
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.method().as_str(), op.method);
                let url = Url::parse(&format!("http://localhost{}", request.url())).unwrap();
                let mut expected = op.path.clone();
                for p in &op.parameters {
                    let v = format!("fixture-{}", p.name);
                    match p.location.as_str() {
                        "path" => expected = expected.replace(&format!("{{{}}}", p.name), &v),
                        "query" => {
                            assert!(url.query_pairs().any(|(k, val)| k == p.name && val == v))
                        }
                        "header" => assert!(
                            request.headers().iter().any(|h| h
                                .field
                                .as_str()
                                .as_str()
                                .eq_ignore_ascii_case(&p.name)
                                && h.value.as_str() == v)
                        ),
                        kind => panic!("Unhandled parameter {kind}"),
                    }
                }
                assert_eq!(url.path(), expected);
                assert!(request.headers().iter().any(
                    |h| h.field.equiv("Authorization") && h.value.as_str() == "Bearer fixture"
                ));
                let mut bytes = Vec::new();
                request.as_reader().read_to_end(&mut bytes).unwrap();
                if op.request_types.iter().any(|t| t == "application/json") {
                    assert_eq!(
                        serde_json::from_slice::<Value>(&bytes).unwrap(),
                        if op.command == "create-phone-call" {
                            call.clone()
                        } else if op.command == "delete-agent-sessions" {
                            json!({"session_ids":["one"]})
                        } else {
                            json!({"name":"wire fixture"})
                        }
                    );
                } else if !op.body_fields.is_empty() {
                    let body = String::from_utf8(bytes).unwrap();
                    for f in &op.body_fields {
                        if op.command == "create-knowledge-source" && f == "url" {
                            continue;
                        }
                        assert!(
                            body.contains(&format!("name=\"{f}\"")),
                            "{}: {f}",
                            op.command
                        );
                    }
                    assert!(body.contains("wire fixture"));
                } else {
                    assert!(bytes.is_empty());
                }
                let reply = match op.command.as_str() {
                    "delete-agent-sessions" => Reply::from_string(
                        r#"{"results":[{"session_id":"one","outcome":"deleted"}]}"#,
                    ),
                    "export-campaign" => Reply::from_string("number,status\n").with_header(
                        tiny_http::Header::from_bytes("Content-Type", "text/csv; charset=utf-8")
                            .unwrap(),
                    ),
                    "add-campaign-contacts" => Reply::from_string(r#"{"added":1,"rejected":[]}"#),
                    "add-do-not-call-numbers" => Reply::from_string(r#"{"added":1,"invalid":[]}"#),
                    "remove-do-not-call-numbers" => {
                        Reply::from_string(r#"{"removed":1,"invalid":[]}"#)
                    }
                    _ => Reply::from_string("{}"),
                };
                request.respond(reply).unwrap();
            }
        });
        for op in operations() {
            assert!(seen.insert((&op.method, &op.path)));
            let mut args = vec!["agent".to_owned(), op.command.clone()];
            if op.command == "delete" {
                args.extend(["--confirm-name".into(), "客服 测试".into()]);
            }
            if op.command == "export-campaign" {
                args.extend([
                    "--output".into(),
                    temp.path().join("export.csv").to_str().unwrap().to_owned(),
                ]);
            }
            if matches!(
                op.command.as_str(),
                "publish"
                    | "create-phone-call"
                    | "purchase-or-import-phone-number"
                    | "release-phone-number"
                    | "delete-agent-sessions"
                    | "start-campaign"
                    | "resume-campaign"
                    | "stop-campaign"
                    | "delete-campaign"
                    | "add-campaign-contacts"
                    | "clear-campaign-contacts"
                    | "remove-campaign-contact"
                    | "remove-do-not-call-numbers"
                    | "remove-do-not-call-entry"
            ) {
                args.push("--yes".into());
            }
            for p in &op.parameters {
                if p.location != "path" {
                    args.push(format!("--{}", p.name.replace('_', "-")));
                }
                args.push(format!("fixture-{}", p.name));
            }
            if op.command == "delete-agent-sessions" {
                args.push("one".into());
            } else if op.request_types.iter().any(|t| t == "application/json") {
                let body = if op.command == "create-phone-call" {
                    call_file.to_str().unwrap()
                } else {
                    path
                };
                args.extend(["--body".into(), body.to_owned()]);
            } else {
                for f in &op.body_fields {
                    if op.command == "create-knowledge-source" && f == "url" {
                        continue;
                    }
                    args.extend([
                        format!("--{}", f.replace('_', "-")),
                        if matches!(f.as_str(), "file" | "source") {
                            path
                        } else if f == "refresh_frequency" {
                            "off"
                        } else {
                            "value"
                        }
                        .to_owned(),
                    ]);
                }
            }
            let parsed = root.clone().try_get_matches_from(&args).unwrap();
            let (name, m) = parsed.subcommand().unwrap();
            dispatch(&api, name, m, Some(op)).unwrap();
            let short = phone::catalog_command(name);
            if short.starts_with("fa agent campaign ") || short.starts_with("fa agent do-not-call ")
            {
                let mut alias = short.split_whitespace().skip(1).collect::<Vec<_>>();
                alias.extend(args.iter().skip(2).map(String::as_str));
                let alias_parsed = root.clone().try_get_matches_from(&alias).unwrap();
                assert_eq!(phone::resolve(&alias_parsed).unwrap().0, name);
                if args.iter().any(|a| a == "--yes") {
                    for full in [alias, args.iter().map(String::as_str).collect()] {
                        let error = root
                            .clone()
                            .try_get_matches_from(full.into_iter().filter(|s| *s != "--yes"))
                            .unwrap_err();
                        assert_eq!(
                            error.kind(),
                            clap::error::ErrorKind::MissingRequiredArgument
                        );
                        assert!(error.to_string().contains("--yes"));
                    }
                }
            }
        }
        reader.join().unwrap();
    });
    assert_eq!(seen.len(), 116);
    assert_eq!(
        fs::read_to_string(temp.path().join("export.csv")).unwrap(),
        "number,status\n"
    );
}

#[test]
fn agent_updates_preserve_user_fields_without_adding_defaults() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("draft.json");
    let draft = "update-draft-config";
    let config = "/v1/agent/agents/demo/config";
    let mut cases = vec![(
        draft,
        config,
        json!({"conversation":{"transfer_destinations":[{
            "type":"phone","phone_number":"+12025550123","mode":"warm","post_dial_digits":"w204#",
            "warm_briefing_type":"fixed","warm_briefing_instructions":"Hello",
            "warm_connected_tone":true,"warm_connected_announcement_mode":"fixed","warm_connected_announcement_message":"Connected"
        }]}}),
    )];
    for key in [json!("0"), json!("*"), json!("#"), Value::Null] {
        cases.push((
            draft,
            config,
            json!({
                "voice":{"additional_voices":[{"language":"es","voice_id":"voice-es"}]},
                "conversation":{"transfer_destinations":[{
                    "type":"phone","label":"Sales","phone_number":"+12025550123",
                    "mode":"warm","warm_connect":"confirm","warm_accept_key":key
                }]}
            }),
        ));
    }
    for dates in [json!([]), json!(["2027-01-01"])] {
        cases.push((
            "update-campaign",
            "/v1/agent/campaigns/demo",
            json!({"calling_hours":{"timezone":"UTC","excluded_dates":dates}}),
        ));
    }
    for setting in [json!(true), json!(false), Value::Null] {
        cases.push((
            draft,
            config,
            json!({"llm":{"custom":{
                "base_url":"https://example.invalid/v1", "model":"demo",
                "send_session_context":setting
            }}}),
        ));
    }
    for timeout in [json!(1000), json!(10000), json!(60000), Value::Null] {
        cases.push((
            draft,
            config,
            json!({"llm":{"custom":{
                "base_url":"https://example.invalid/v1", "model":"demo",
                "response_timeout_ms":timeout
            }}}),
        ));
    }
    for (name, endpoint, body) in cases {
        let op = operations().iter().find(|op| op.command == name).unwrap();
        let parsed = commands(Command::new("agent"))
            .try_get_matches_from(["agent", name, "demo", "--body", path.to_str().unwrap()])
            .unwrap();
        fs::write(&path, body.to_string()).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut request = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(request.method().as_str(), "PATCH");
                assert_eq!(request.url(), endpoint);
                let payload: Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert_eq!(payload, body);
                request
                    .respond(Reply::from_string(payload.to_string()))
                    .unwrap();
            });
            let result = dispatch(&api, name, parsed.subcommand().unwrap().1, Some(op)).unwrap();
            assert_eq!(result.data, body);
        });
    }
}

#[test]
fn delete_refuses_stale_name_or_mismatched_lookup() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    thread::scope(|scope| {
        scope.spawn(|| {
            for row in [
                json!({"agent_id":"agent","name":"renamed"}),
                json!({"agent_id":"other","name":"old"}),
            ] {
                let r = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(r.method().as_str(), "GET");
                r.respond(Reply::from_string(row.to_string())).unwrap();
            }
        });
        let parsed = commands(Command::new("agent"))
            .try_get_matches_from(["agent", "delete", "agent", "--confirm-name", "old"])
            .unwrap();
        let m = parsed.subcommand().unwrap().1;
        let op = operations().iter().find(|op| op.command == "delete");
        for _ in 0..2 {
            assert!(dispatch(&api, "delete", m, op).is_err());
        }
    });
    assert!(server.try_recv().unwrap().is_none());
}

fn run(agent: &str, batch: &str) -> Value {
    json!({"status":"passed","needs_review":false,"run_id":"run1","test_id":"test1","agent_id":agent,"batch_id":batch,"config_hash":"draft"})
}

fn batch() -> Value {
    json!({"completed":true,"status":"completed","agent_id":"agent","batch_id":"batch","run_count":1,"queued":0,"running":0,"passed":1,"failed":0,"errors":0,"cancelled":0,"runs":[run("agent","batch")]})
}

#[test]
fn only_publish_a_complete_correlated_verdict() {
    assert_eq!(
        runs::verdict(&batch(), "agent", "batch").unwrap(),
        (true, Some("draft".into()))
    );
    let mut cases = Vec::new();
    for (field, value) in [
        ("failed", json!(1)),
        ("errors", json!(1)),
        ("cancelled", json!(1)),
        ("run_count", json!(0)),
        ("runs", json!([])),
    ] {
        let mut b = batch();
        b[field] = value;
        cases.push(b);
    }
    for (field, value) in [
        ("status", json!("cancelled")),
        ("status", json!("failed")),
        ("needs_review", json!(true)),
        ("batch_id", json!("other")),
        ("agent_id", json!("other")),
        ("config_hash", Value::Null),
    ] {
        let mut b = batch();
        b["runs"][0][field] = value;
        cases.push(b);
    }
    for differing_hash in [false, true] {
        let mut b = batch();
        let mut second = run("agent", "batch");
        if differing_hash {
            second["run_id"] = json!("run2");
            second["config_hash"] = json!("changed");
        }
        b["run_count"] = json!(2);
        b["passed"] = json!(2);
        b["runs"].as_array_mut().unwrap().push(second);
        cases.push(b);
    }
    for b in cases {
        assert!(!runs::verdict(&b, "agent", "batch").unwrap().0, "{b}");
    }
}

#[test]
fn check_submits_once_resumes_and_times_out() {
    for mode in ["create", "resume", "timeout", "failed"] {
        let server = Server::http("127.0.0.1:0").unwrap();
        let api = local(&server);
        let mut args = vec!["agent", "check", "agent", "--timeout", "1"];
        if mode != "create" {
            args.extend(["--batch", "batch"]);
        }
        let parsed = commands(Command::new("agent"))
            .try_get_matches_from(args)
            .unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                if mode == "create" {
                    let mut r = server.recv().unwrap();
                    assert_eq!(r.url(), "/v1/agent/agents/agent/tests/run");
                    assert_eq!(
                        serde_json::from_reader::<_, Value>(r.as_reader()).unwrap(),
                        json!({"all":true})
                    );
                    r.respond(Reply::from_string(r#"{"batch_id":"batch"}"#))
                        .unwrap();
                }
                let r = server.recv().unwrap();
                assert_eq!(r.method().as_str(), "GET");
                assert_eq!(
                    r.url(),
                    "/v1/agent/agents/agent/test-batches/batch?include_runs=true"
                );
                let mut response = batch();
                if mode == "timeout" {
                    response["completed"] = json!(false);
                    response["status"] = json!("running");
                }
                if mode == "failed" {
                    response["runs"][0]["status"] = json!("failed");
                }
                r.respond(Reply::from_string(response.to_string())).unwrap();
            });
            let result = runs::check(&api, parsed.subcommand().unwrap().1);
            if mode == "timeout" {
                assert!(result.is_err());
            } else {
                let report = result.unwrap();
                assert_eq!(report.exit, u8::from(mode == "failed"));
                assert_eq!(report.data["publish_body"].is_null(), mode == "failed");
            }
        });
    }
}

#[test]
fn recordings_preserve_existing_file_and_handle_missing_track() {
    let op = operations()
        .iter()
        .find(|o| o.command == "get-agent-session-recording")
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("recording.wav");
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let parse = || {
        commands(Command::new("agent"))
            .try_get_matches_from([
                "agent",
                &op.command,
                "session",
                "--track",
                "agent",
                "-o",
                file.to_str().unwrap(),
            ])
            .unwrap()
    };
    fs::write(&file, "existing").unwrap();
    assert!(dispatch(&api, &op.command, parse().subcommand().unwrap().1, Some(op)).is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "existing");
    fs::remove_file(&file).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            server
                .recv()
                .unwrap()
                .respond(Reply::from_string(r#"{"tracks":[]}"#))
                .unwrap()
        });
        assert!(dispatch(&api, &op.command, parse().subcommand().unwrap().1, Some(op)).is_err());
    });
    assert!(!file.exists());
}

#[test]
fn grouped_call_generates_a_recoverable_key_and_sends_the_recipient_once() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let root = commands(Command::new("agent"));
    let args = root
        .try_get_matches_from([
            "agent",
            "call",
            "start",
            "--agent",
            "demo",
            "--from-number-id",
            "line",
            "--to",
            "+12025550123",
            "--yes",
        ])
        .unwrap();
    let (name, m) = phone::resolve(&args).unwrap();
    let op = operations().iter().find(|op| op.command == name);
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut request = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), "/v1/agent/phone-calls");
            let key = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Idempotency-Key"))
                .unwrap();
            let suffix = key.value.as_str().strip_prefix("fa-").unwrap();
            assert_eq!(suffix.len(), 32);
            assert!(suffix.bytes().all(|c| c.is_ascii_hexdigit()));
            let payload: Value = serde_json::from_reader(request.as_reader()).unwrap();
            assert_eq!(
                payload,
                json!({"agent_id":"demo","phone_number_id":"line","to_number":"+12025550123"})
            );
            request
                .respond(Reply::from_string(r#"{"session_id":"fixture"}"#))
                .unwrap();
        });
        assert_eq!(
            dispatch(&api, name, m, op).unwrap().data["session_id"],
            "fixture"
        );
    });
}

#[test]
fn project_pull_force_diff_exit_code_and_declarative_new_resources() {
    let dir = tempfile::tempdir().unwrap();
    let project_dir = dir.path().join("my-agent");
    fs::create_dir(&project_dir).unwrap();
    // Recover from an empty lock file left in the project directory.
    fs::write(project_dir.join(".fishaudio.lock"), b"").unwrap();

    let server = Server::http("127.0.0.1:0").unwrap();
    let mut api = local(&server);
    api.team_id = Some("team-1".into());
    let root = commands(Command::new("agent"));

    let initial_doc = json!({
        "agent_id": "agent-1",
        "team_id": "team-1",
        "revision": "rev-1",
        "config": {
            "mode": "pipeline",
            "prompt": {"first_message": "Hello"},
            "tools": {"tool_ids": []}
        },
        "tools": {},
        "tests": {},
        "test_ids": [],
        "references": {}
    });
    let updated_doc = json!({
        "agent_id": "agent-1",
        "team_id": "team-1",
        "revision": "rev-2",
        "config": {
            "mode": "realtime",
            "prompt": {"first_message": "Hi there"},
            "tools": {"tool_ids": ["tool-srv-1"]}
        },
        "tools": {
            "tool-srv-1": {"name": "Lookup", "headers": [{"name": "X-Api-Key", "value": "secret-val"}]}
        },
        "tests": {
            "test-srv-1": {"name": "Smoke", "expectation": "Greets"}
        },
        "test_ids": ["test-srv-1"],
        "references": {}
    });

    thread::scope(|scope| {
        let initial_clone = initial_doc.clone();
        let updated_clone = updated_doc.clone();
        scope.spawn(move || {
            // 1) pull
            let r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/oauth/cli/agents/agent-1/project");
            r.respond(Reply::from_string(initial_clone.to_string()))
                .unwrap();

            // 2) pull --force
            let r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/oauth/cli/agents/agent-1/project");
            r.respond(Reply::from_string(initial_clone.to_string()))
                .unwrap();

            // 3) diff --exit-code (clean)
            let r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/oauth/cli/agents/agent-1/project");
            r.respond(Reply::from_string(initial_clone.to_string()))
                .unwrap();

            // 4) diff --exit-code (modified with new:lookup & new:smoke)
            let r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/oauth/cli/agents/agent-1/project");
            r.respond(Reply::from_string(initial_clone.to_string()))
                .unwrap();

            // 5) push: GET current project
            let r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.url(), "/oauth/cli/agents/agent-1/project");
            r.respond(Reply::from_string(initial_clone.to_string()))
                .unwrap();

            // 6) push: POST /v1/agent/tools
            let mut r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!((r.method().as_str(), r.url()), ("POST", "/v1/agent/tools"));
            let tool_body: Value = serde_json::from_reader(r.as_reader()).unwrap();
            assert_eq!(tool_body["name"], "Lookup");
            r.respond(Reply::from_string(r#"{"tool_id":"tool-srv-1"}"#))
                .unwrap();

            // 7) push: POST /v1/agent/tests
            let mut r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!((r.method().as_str(), r.url()), ("POST", "/v1/agent/tests"));
            let test_body: Value = serde_json::from_reader(r.as_reader()).unwrap();
            assert_eq!(test_body["agent_ids"], json!(["agent-1"]));
            r.respond(Reply::from_string(r#"{"test_id":"test-srv-1"}"#))
                .unwrap();

            // 8) push: PATCH /oauth/cli/agents/agent-1/project with substituted IDs
            let mut r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(
                (r.method().as_str(), r.url()),
                ("PATCH", "/oauth/cli/agents/agent-1/project")
            );
            let patch: Value = serde_json::from_reader(r.as_reader()).unwrap();
            assert_eq!(patch["config"]["tools"]["tool_ids"], json!(["tool-srv-1"]));
            assert_eq!(patch["test_ids"], json!(["test-srv-1"]));
            assert_eq!(patch["config"]["mode"], "realtime");
            assert_eq!(patch["config"]["prompt"]["first_message"], "Hi there");
            r.respond(Reply::from_string(updated_clone.to_string()))
                .unwrap();
        });

        let dir_str = project_dir.to_str().unwrap();
        // 1) pull
        let m = root
            .clone()
            .try_get_matches_from(["agent", "pull", "agent-1", "--dir", dir_str])
            .unwrap();
        let pulled = project::execute(&api, "pull", m.subcommand().unwrap().1).unwrap();
        assert!(pulled.human.contains("Pulled agent agent-1"));
        assert!(project_dir.join("agent.json").is_file());
        #[cfg(unix)]
        assert!(!project_dir.join(".fishaudio.lock").exists());

        // Pull again without --force fails
        assert!(project::execute(&api, "pull", m.subcommand().unwrap().1).is_err());

        // 2) pull --force succeeds
        let m = root
            .clone()
            .try_get_matches_from(["agent", "pull", "agent-1", "--dir", dir_str, "--force"])
            .unwrap();
        project::execute(&api, "pull", m.subcommand().unwrap().1).unwrap();

        // 3) diff --exit-code on clean dir exits 0
        let diff_m = root
            .clone()
            .try_get_matches_from(["agent", "diff", "--dir", dir_str, "--exit-code"])
            .unwrap();
        let clean = project::execute(&api, "diff", diff_m.subcommand().unwrap().1).unwrap();
        assert_eq!(clean.exit, 0);
        assert_eq!(clean.data["changed"], false);

        // Edit agent.json with prompt change + declarative new:lookup & new:smoke
        let mut edited: Value =
            serde_json::from_slice(&fs::read(project_dir.join("agent.json")).unwrap()).unwrap();
        edited["config"]["mode"] = json!("realtime");
        edited["config"]["prompt"]["first_message"] = json!("Hi there");
        edited["config"]["tools"]["tool_ids"] = json!(["new:lookup"]);
        edited["tools"]["new:lookup"] = json!({
            "name": "Lookup",
            "headers": [{"name": "Authorization", "value": "Bearer top-secret"}]
        });
        edited["test_ids"] = json!(["new:smoke"]);
        edited["tests"]["new:smoke"] = json!({"name": "Smoke", "expectation": "Greets"});
        fs::write(
            project_dir.join("agent.json"),
            serde_json::to_vec_pretty(&edited).unwrap(),
        )
        .unwrap();

        // 4) diff --exit-code returns exit 1 and redacts secret header
        let dirty = project::execute(&api, "diff", diff_m.subcommand().unwrap().1).unwrap();
        assert_eq!(dirty.exit, 1);
        assert_eq!(dirty.data["changed"], true);
        assert!(!dirty.human.contains("top-secret"));
        assert!(!dirty.data.to_string().contains("top-secret"));
        assert!(dirty.human.contains("Hi there") && dirty.human.contains("new:lookup"));

        // 5-8) push creates resources, patches project, and rewrites canonical agent.json
        let push_m = root
            .clone()
            .try_get_matches_from(["agent", "push", "--dir", dir_str])
            .unwrap();
        let pushed = project::execute(&api, "push", push_m.subcommand().unwrap().1).unwrap();
        assert_eq!(pushed.data["revision"], "rev-2");
        assert_eq!(pushed.data["created_tools"]["new:lookup"], "tool-srv-1");
        assert_eq!(pushed.data["created_tests"]["new:smoke"], "test-srv-1");
        let canonical: Value =
            serde_json::from_slice(&fs::read(project_dir.join("agent.json")).unwrap()).unwrap();
        assert_eq!(canonical["config"]["mode"], "realtime");
        assert_eq!(canonical["revision"], "rev-2");
        assert!(canonical["tools"]["tool-srv-1"].is_object());
        assert!(canonical["tools"]["new:lookup"].is_null());
    });

    // Verify human formatter for agent list
    let list_human = render_agent_human(
        "list",
        &json!({"items":[{"agent_id":"a1","name":"Bot","status":"published","live_version":2}],"total":1}),
    )
    .unwrap();
    assert!(
        list_human.contains("a1  Bot")
            && list_human.contains("v2")
            && list_human.contains("Total: 1")
    );
}

#[test]
fn disclosure_files_and_private_preview_are_discoverable() {
    let root = commands(Command::new("agent"));
    for (cmd, method, path) in [
        ("list-disclosure-clips", "GET", "/v1/agent/disclosure-clips"),
        (
            "create-disclosure-clip",
            "POST",
            "/v1/agent/disclosure-clips",
        ),
        (
            "delete-disclosure-clip",
            "DELETE",
            "/v1/agent/disclosure-clips/{asset_id}",
        ),
        (
            "preview-background-sound",
            "GET",
            "/v1/agent/background-sounds/{asset_id}/preview",
        ),
    ] {
        let op = operations().iter().find(|op| op.command == cmd).unwrap();
        assert_eq!((op.method.as_str(), op.path.as_str()), (method, path));
        if cmd != "list-disclosure-clips" {
            assert!(root.clone().try_get_matches_from(["agent", cmd]).is_err());
        }
    }
    let output = output_for(
        "preview-background-sound",
        json!({"url":"https://example.invalid/private", "expires_at":"2030-01-01"}),
    )
    .unwrap();
    assert!(!output.human.contains("example.invalid"));
    assert!(output.human.contains("2030-01-01"));
    assert_eq!(output.data["url"], "https://example.invalid/private");
}

fn run_fixture(args: &[&str], replies: &[(&str, &str, u16, Value)]) -> Result<Output> {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let parsed = commands(Command::new("agent")).try_get_matches_from(args)?;
    let (name, m) = phone::resolve(&parsed)?;
    let op = operations().iter().find(|op| op.command == name);
    thread::scope(|scope| {
        scope.spawn(|| {
            for (method, path, status, body) in replies {
                let r = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(r.method().as_str(), *method);
                if path.starts_with("/apikey/")
                    || path.starts_with("/v1/")
                    || path.starts_with("/model/")
                {
                    assert_eq!(r.url(), *path);
                } else {
                    assert_eq!(r.url(), format!("/v1/agent/agents{path}"));
                }
                r.respond(
                    Reply::from_string(body.to_string())
                        .with_status_code(*status)
                        .with_header(
                            tiny_http::Header::from_bytes("x-request-id", "fixture-id").unwrap(),
                        ),
                )
                .unwrap();
            }
        });
        dispatch(&api, name, m, op)
    })
}

const VERSIONS: &str = "/demo/versions?page_size=100";

#[test]
fn live_reads_follow_a_rollback_across_pages() {
    let config = json!({"agent_id":"demo","mode":"pipeline"});
    let live = json!({"is_live":true,"version_number":3,"config_hash":"abc"});
    let mut detail = live.clone();
    detail["config"] = config.clone();
    let page = json!({"versions":[live],"has_more":false});
    assert!(
        render_agent_human("list-agent-versions", &page)
            .unwrap()
            .starts_with("v3 [live]")
    );
    let replies = [
        (
            "GET",
            VERSIONS,
            200,
            json!({"versions":[{"version_number":9,"is_live":false}],"has_more":true,"next_cursor":"a+b"}),
        ),
        (
            "GET",
            "/demo/versions?page_size=100&cursor=a%2Bb",
            200,
            page,
        ),
        ("GET", "/demo/versions/3", 200, detail.clone()),
    ];
    assert_eq!(
        run_fixture(&["agent", "get-live-config", "demo"], &replies)
            .unwrap()
            .data,
        config
    );
    assert_eq!(
        run_fixture(&["agent", "get-agent-version", "demo", "live"], &replies)
            .unwrap()
            .data,
        detail
    );
    assert_eq!(
        run_fixture(&["agent", "get-agent-version", "demo", "3"], &replies[2..])
            .unwrap()
            .data,
        detail
    );
}

#[test]
fn live_reads_never_substitute_the_draft_or_a_stale_snapshot() {
    let args = ["agent", "get-live-config", "demo"];
    let empty = run_fixture(
        &args,
        &[(
            "GET",
            VERSIONS,
            200,
            json!({"versions":[],"has_more":false}),
        )],
    )
    .err()
    .unwrap();
    assert_eq!(
        empty.downcast_ref::<crate::Failure>().unwrap().0,
        "agent_not_published"
    );
    for detail in [
        json!({"version_number":2,"is_live":false,"config_hash":"abc","config":{}}),
        json!({"version_number":2,"is_live":true,"config_hash":"other","config":{}}),
        json!({"version_number":2,"is_live":true,"config_hash":"abc","config":{"agent_id":"other"}}),
    ] {
        let err = run_fixture(&args,&[
            ("GET",VERSIONS,200,json!({"versions":[{"is_live":true,"version_number":2,"config_hash":"abc"}],"has_more":false})),
            ("GET","/demo/versions/2",200,detail)
        ]).err().unwrap();
        assert_eq!(
            err.downcast_ref::<crate::Failure>().unwrap().0,
            "live_version_changed"
        );
    }
    let page = json!({"versions":[],"has_more":true,"next_cursor":"stuck"});
    assert!(
        run_fixture(
            &args,
            &[
                ("GET", VERSIONS, 200, page.clone()),
                (
                    "GET",
                    "/demo/versions?page_size=100&cursor=stuck",
                    200,
                    page
                )
            ]
        )
        .is_err()
    );
    assert!(
        run_fixture(
            &args,
            &[("GET", VERSIONS, 200, json!({"versions":[],"has_more":true}))]
        )
        .is_err()
    );
}

#[test]
fn publish_summary_is_opt_in_for_json_and_preserves_created() {
    for created in [true, false] {
        let short =
            json!({"version_number":7,"is_live":true,"created":created,"config_hash":"abc"});
        let mut full = short.clone();
        full["config"] = json!({"prompt":"private"});
        let replies = [("POST", "/demo/publish", 200, full.clone())];
        let output = run_fixture(&["agent", "publish", "demo", "--yes"], &replies).unwrap();
        assert_eq!(output.data, full);
        assert!(output.human.contains("v7 (live)") && !output.human.contains("private"));
        assert_eq!(
            run_fixture(
                &["agent", "publish", "demo", "--summary", "--yes"],
                &replies
            )
            .unwrap()
            .data,
            short
        );
    }
    assert!(versions::publish_output(json!({}), true).is_err());
}

#[test]
fn validation_errors_keep_every_field_without_echoing_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("body.json");
    fs::write(&path, "{}").unwrap();
    let args = ["agent", "create", "--body", path.to_str().unwrap()];
    for count in [5, 20] {
        let rows:Vec<_> = (0..count).map(|i|json!({
            "field":format!("config.field{i}"), "in":"body","code":"unknown",
            "message":"Unknown field\n\u{1b}sk-fish-example", "input":"private".repeat(128), "ctx":{"password":"hidden"}
        })).collect();
        let error = run_fixture(
            &args,
            &[(
                "POST",
                "",
                422,
                json!({"message":"Invalid fields","errors":rows}),
            )],
        )
        .err()
        .unwrap();
        let (exit, raw) = crate::format_failure(&error, true);
        let (_, human) = crate::format_failure(&error, false);
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        let err = &parsed["error"];
        assert_eq!(exit, 1);
        assert_eq!(err["http_status"], 422);
        assert_eq!(err["request_id"], "fixture-id");
        assert_eq!(err["retryable"], false);
        assert_eq!(err["errors"].as_array().unwrap().len(), count);
        assert_eq!(human.matches("\n  - ").count(), count);
        for i in 0..count {
            assert_eq!(err["errors"][i]["field"], format!("config.field{i}"));
            assert!(human.contains(&format!("config.field{i}:")));
        }
        for output in [human, raw] {
            assert!(output.contains("[redacted]"));
            for banned in ["sk-fish-example", "private", "hidden", "\u{1b}"] {
                assert!(!output.contains(banned));
            }
        }
    }
    let detail = vec![
        json!({"loc":["body","tools",2],"msg":"Required","type":"missing","input":"private"});
        6
    ];
    let legacy = run_fixture(&args, &[("POST", "", 422, json!({"detail":detail}))])
        .err()
        .unwrap();
    let v: Value = serde_json::from_str(&crate::format_failure(&legacy, true).1).unwrap();
    assert_eq!(v["error"]["errors"].as_array().unwrap().len(), 6);
    assert_eq!(
        v["error"]["errors"][0],
        json!({"field":"body.tools.2","code":"missing","message":"Required"})
    );
    let plain = run_fixture(&args, &[("POST", "", 422, json!({"message":"Bad value"}))])
        .err()
        .unwrap();
    let v: Value = serde_json::from_str(&crate::format_failure(&plain, true).1).unwrap();
    assert!(v["error"].get("errors").is_none());
}

const DESTINATION: &str = "/apikey/self?include_agent_context=true";

fn export_fixture(file: &str, source: &str, config: Value) -> Result<()> {
    let mut replies = vec![
        ("GET", "/apikey/self", 200, json!({"team_id":"source"})),
        (
            "GET",
            "/demo",
            200,
            json!({"agent_id":"demo","name":"Agent","workspace_id":"a"}),
        ),
    ];
    if source == "--live" {
        let live = json!({"is_live":true,"version_number":3,"config_hash":"abc"});
        let mut detail = live.clone();
        detail["config"] = config;
        replies.push((
            "GET",
            VERSIONS,
            200,
            json!({"versions":[live],"has_more":false}),
        ));
        replies.push(("GET", "/demo/versions/3", 200, detail));
    } else {
        replies.push(("GET", "/demo/config", 200, config));
    }
    replies.extend([
        (
            "GET",
            "/v1/agent/tests?agent_id=demo&page_size=100",
            200,
            json!({"tests":[],"has_more":false}),
        ),
        (
            "GET",
            "/v1/agent/phone-numbers?agent_id=demo&page_size=100",
            200,
            json!({"phone_numbers":[],"has_more":false}),
        ),
    ]);
    run_fixture(&["fa", "export", "demo", source, "-o", file], &replies)?;
    Ok(())
}

fn destination() -> Value {
    json!({"team_id":"team","agent_workspace_id":"b","team_name":"Destination","key_type":"scoped","effective_scopes":["agents:read","agents:write"]})
}
#[test]
fn transfer_removes_credentials_and_refuses_incomplete_or_changed_files() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("transfer.json");
    let file = f.to_str().unwrap();
    export_fixture(file,"--draft",json!({
        "agent_id":"demo","config_hash":"hash","updated_at":"then",
        "tools":{"tool_ids":["src"],"integrations":[{"provider_key":"google","account_email":"private"}]},
        "voice":{"voice_id":"private-voice"},
        "knowledge_base":{"knowledge_source_ids":["k"],"knowledge_sources":[{"text":"private"}]},
        "llm":{"custom":{"api_key":"private","base_url":"private","send_session_context":true}},
        "variables":{"defaults":{"token":"private"}},
        "conversation":{"transfer_destinations":[{"auth_password":"private"}]},
        "webhooks":{"post_call":[{"url":"private","has_secret":true,"secret":"private"}]}
    })).unwrap();
    let raw = fs::read_to_string(file).unwrap();
    assert!(!raw.replace("private-voice", "").contains("private"));
    assert!(!raw.contains("send_session_context"));
    let mut saved: Value = serde_json::from_str(&raw).unwrap();
    let cfg = &saved["transfer"]["body"]["config"];
    assert!(cfg.get("agent_id").is_none() && cfg["tools"].get("integrations").is_none());
    assert_eq!(
        saved["transfer"]["dependencies"].as_object().unwrap().len(),
        8
    );
    let args = ["fa", "import", file, "--dry-run"];
    let mut info = destination();
    info["effective_scopes"] = json!(["agents:read"]);
    let blocked = run_fixture(&args, &[("GET", DESTINATION, 200, info)]).unwrap();
    assert_eq!(blocked.exit, 1);
    assert_eq!(
        blocked.data["dependencies"]["/webhooks/post_call"]["required_secrets"],
        json!(["/0/secret"])
    );
    assert_eq!(blocked.data["blockers"].as_array().unwrap().len(), 9);
    assert_eq!(blocked.data["manual"], json!(["/integrations/0"]));
    assert!(run_fixture(&["fa", "export", "demo", "--draft", "-o", file], &[]).is_err());
    saved["transfer"]["body"]["name"] = json!("Changed");
    fs::write(file, saved.to_string()).unwrap();
    assert!(run_fixture(&args, &[]).is_err());
}

fn transfer_id(saved: &Value) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "{:x}",
        Sha256::digest(format!(
            "agent-import-v1:team:{}",
            saved["transfer"]["import_id"].as_str().unwrap()
        ))
    )[..32]
        .to_owned()
}

fn import_voice_fixture(file: &str, id: &str, voice: Value) -> Result<Output> {
    run_fixture(
        &[
            "fa",
            "import",
            file,
            "--confirm-team",
            "team",
            "--confirm-workspace",
            "b",
        ],
        &[
            ("GET", DESTINATION, 200, destination()),
            ("GET", &format!("/{id}"), 404, json!({})),
            (
                "POST",
                "",
                201,
                json!({"agent_id":id,"workspace_id":"b","publication_state":"draft"}),
            ),
            (
                "GET",
                &format!("/{id}/config"),
                200,
                json!({"agent_id":id,"voice":voice}),
            ),
        ],
    )
}

#[test]
fn transfer_handles_empty_additional_voices_and_legacy_files() {
    for source in ["--draft", "--live"] {
        for voice in [json!({}), json!({"additional_voices":[]})] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("transfer.json");
            let file = path.to_str().unwrap();
            export_fixture(file, source, json!({"agent_id":"demo","voice":voice})).unwrap();
            let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            assert_eq!(saved["transfer"]["body"]["config"]["voice"], voice);
            let result =
                import_voice_fixture(file, &transfer_id(&saved), json!({"additional_voices":[]}))
                    .unwrap();
            assert_eq!(result.data["verified"], true);
        }
    }
}

#[test]
fn transfer_maps_additional_library_voices_and_keeps_live3_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transfer.json");
    let file = path.to_str().unwrap();
    let voice = json!({"engine":"live3","voice_id":"clara","additional_voices":[
        {"language":"es","voice_id":"source-es"},
        {"language":"fr","voice_id":"nora"},
        {"language":"it","voice_id":"source-it"}
    ]});
    export_fixture(file, "--live", json!({"agent_id":"demo","voice":voice})).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let id = transfer_id(&saved);
    let lookup = format!("/{id}");
    let draft = format!("/{id}/config");
    let team = ("GET", DESTINATION, 200, destination());
    let absent = ("GET", lookup.as_str(), 404, json!({}));
    let es = "/voice/additional_voices/0/voice_id";
    let it = "/voice/additional_voices/2/voice_id";
    let pre = run_fixture(
        &["fa", "import", file, "--dry-run"],
        &[team.clone(), absent.clone()],
    )
    .unwrap();
    assert_eq!(pre.exit, 1);
    assert_eq!(pre.data["map_template"], json!({es:null,it:null}));
    assert_eq!(pre.data["dependencies"][es]["source_id"], "source-es");
    assert_eq!(pre.data["dependencies"][it]["kind"], "voice");

    let map = dir.path().join("map.json");
    fs::write(&map, json!({es:"dest-es",it:"dest-it"}).to_string()).unwrap();
    let args = [
        "fa",
        "import",
        file,
        "--map",
        map.to_str().unwrap(),
        "--confirm-team",
        "team",
        "--confirm-workspace",
        "b",
    ];
    let spanish = ("GET", "/model/dest-es", 200, json!({"_id":"dest-es"}));
    let denied = run_fixture(
        &args,
        &[
            team.clone(),
            spanish.clone(),
            ("GET", "/model/dest-it", 403, json!({})),
            absent.clone(),
        ],
    )
    .unwrap();
    assert_eq!(denied.exit, 1);
    assert!(denied.data["blockers"][0].as_str().unwrap().contains(it));
    let mut readback = voice;
    readback["additional_voices"][0]["voice_id"] = json!("dest-es");
    readback["additional_voices"][2]["voice_id"] = json!("dest-it");
    let result = run_fixture(
        &args,
        &[
            team,
            spanish,
            ("GET", "/model/dest-it", 200, json!({"_id":"dest-it"})),
            absent,
            (
                "POST",
                "",
                201,
                json!({"agent_id":id,"workspace_id":"b","publication_state":"draft"}),
            ),
            ("GET", &draft, 200, json!({"agent_id":id,"voice":readback})),
        ],
    )
    .unwrap();
    assert_eq!(result.data["verified"], true);
    assert_eq!(
        result.data["mapped_ids"],
        json!({es:"dest-es",it:"dest-it"})
    );
}

#[test]
fn transfer_preserves_voice_fallback_and_accepts_defaults_for_older_files() {
    for (source, engine, fallback) in [
        ("--draft", "fish_tts", Some("fish_tts")),
        ("--live", "live3", Some("none")),
        ("--draft", "live3", None),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transfer.json");
        let file = path.to_str().unwrap();
        let mut voice = json!({"engine":engine});
        if let Some(mode) = fallback {
            voice["live3_fallback"] = json!(mode);
        }
        export_fixture(file, source, json!({"agent_id":"demo","voice":voice})).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(saved["transfer"]["body"]["config"]["voice"], voice);

        let readback = json!({
            "engine":engine,
            "live3_fallback":fallback.unwrap_or("fish_tts")
        });
        let result = import_voice_fixture(file, &transfer_id(&saved), readback).unwrap();
        assert_eq!(result.data["verified"], true);
        assert_eq!(result.data["created"], true);
    }
}

#[test]
fn transfer_rejects_changed_fallback_and_identifies_the_created_draft() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transfer.json");
    let file = path.to_str().unwrap();
    export_fixture(
        file,
        "--draft",
        json!({"agent_id":"demo","voice":{"engine":"live3","live3_fallback":"none"}}),
    )
    .unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let id = transfer_id(&saved);
    for voice in [
        json!({"engine":"live3","live3_fallback":"fish_tts"}),
        json!({"engine":"live3","live3_fallback":"none","unknown_setting":"private-value"}),
    ] {
        let err = import_voice_fixture(file, &id, voice).err().unwrap();
        let (exit, payload) = crate::format_failure(&err, true);
        assert_ne!(exit, 0);
        let report: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(report["error"]["retryable"], false);
        let message = report["error"]["message"].as_str().unwrap();
        assert!(message.contains(&format!("Created draft {id}")));
        assert!(message.contains("--dry-run") && message.contains("same transfer file"));
        assert!(!message.contains("private-value"));
    }
}

#[test]
fn transfer_checks_session_sharing_on_primary_and_fallback_endpoints() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transfer.json");
    let file = path.to_str().unwrap();
    let map = dir.path().join("map.json");
    let args = [
        "fa",
        "import",
        file,
        "--map",
        map.to_str().unwrap(),
        "--dry-run",
    ];
    let endpoint = json!({"base_url":"https://model.example.org/v1","model":"demo"});
    for fallback in [false, true] {
        let section = if fallback { "fallback" } else { "custom" };
        let wrap = |custom: Value| {
            if fallback {
                json!({"mode":"manual", "models":[{"custom":custom}]})
            } else {
                custom
            }
        };
        let mut source = endpoint.clone();
        source["send_session_context"] = json!(true);
        export_fixture(
            file,
            "--draft",
            json!({"agent_id":"demo","llm":{section:wrap(source)}}),
        )
        .unwrap();
        let raw = fs::read_to_string(file).unwrap();
        assert!(!raw.contains("send_session_context"));
        let id = transfer_id(&serde_json::from_str(&raw).unwrap());
        let draft = format!("/{id}");
        let read = format!("/{id}/config");
        let tests = format!("/v1/agent/tests?agent_id={id}&page_size=100");
        let key = format!("/llm/{section}");
        for requested in [
            None,
            Some(Value::Null),
            Some(json!(false)),
            Some(json!(true)),
        ] {
            let mut wanted = endpoint.clone();
            if let Some(flag) = &requested {
                wanted["send_session_context"] = flag.clone();
            }
            fs::write(&map, json!({key.as_str():wrap(wanted)}).to_string()).unwrap();
            for enabled in [false, true] {
                let mut actual = endpoint.clone();
                actual["send_session_context"] = json!(enabled);
                let config = json!({"agent_id":id,"llm":{section:wrap(actual)}});
                let agent = json!({"agent_id":id,"workspace_id":"b","name":"Agent","publication_state":"draft"});
                let expected = requested.as_ref().and_then(Value::as_bool).unwrap_or(false);
                let mut replies = vec![
                    ("GET", DESTINATION, 200, destination()),
                    ("GET", draft.as_str(), 200, agent),
                    ("GET", read.as_str(), 200, config),
                ];
                if enabled == expected {
                    replies.push((
                        "GET",
                        tests.as_str(),
                        200,
                        json!({"tests":[],"has_more":false}),
                    ));
                }
                let result = run_fixture(&args, &replies);
                if enabled == expected {
                    assert_eq!(result.unwrap().data["ready"], true);
                } else {
                    let err = result.err().expect("mismatched sharing must block import");
                    assert!(err.to_string().contains("different destination settings"));
                }
            }
        }
        fs::remove_file(&path).unwrap();
    }
}

#[test]
fn transfer_requires_both_guards_and_recovers_after_a_lost_response() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transfer.json");
    let file = path.to_str().unwrap();
    let config = json!({"agent_id":"demo","prompt":{"system_prompt":"Welcome"}});
    export_fixture(file, "--draft", config.clone()).unwrap();
    let args = [
        "fa",
        "import",
        file,
        "--confirm-team",
        "team",
        "--confirm-workspace",
        "b",
    ];
    assert!(run_fixture(&args[..5], &[]).is_err());
    let info = ("GET", DESTINATION, 200, destination());
    let mut changed = args;
    changed[6] = "wrong";
    assert_eq!(
        run_fixture(&changed, std::slice::from_ref(&info))
            .unwrap()
            .exit,
        1
    );
    let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let id = transfer_id(&saved);
    let route = format!("/{id}");
    let missing = ("GET", route.as_str(), 404, json!({}));
    let preview = run_fixture(
        &["fa", "import", file, "--dry-run"],
        &[info.clone(), missing.clone()],
    )
    .unwrap();
    assert_eq!(preview.data["agent_id"], id);
    assert!(
        run_fixture(
            &args,
            &[info.clone(), missing, ("POST", "", 503, json!({}))]
        )
        .is_err()
    );
    let mut agent =
        json!({"agent_id":id,"workspace_id":"b","name":"Agent","publication_state":"draft"});
    let result = run_fixture(
        &args,
        &[
            info.clone(),
            ("GET", &route, 200, agent.clone()),
            (
                "GET",
                &format!("/{id}/config"),
                200,
                json!({"agent_id":id,"prompt":config["prompt"],"voice":{"live3_fallback":"fish_tts"}}),
            ),
            (
                "GET",
                &format!("/v1/agent/tests?agent_id={id}&page_size=100"),
                200,
                json!({"tests":[],"has_more":false}),
            ),
        ],
    )
    .unwrap();
    assert_eq!(result.data["created"], false);
    assert_eq!(result.data["verified"], true);
    agent["publication_state"] = json!("published");
    assert_eq!(
        run_fixture(&args, &[info, ("GET", &route, 200, agent)])
            .unwrap()
            .exit,
        1
    );
}

#[test]
fn campaign_batches_keep_diagnostics_and_fail_on_partial_success() {
    for (name, data) in [
        (
            "add-campaign-contacts",
            json!({"added":2,"rejected":[{"index":2,"reason":"duplicate"}]}),
        ),
        (
            "add-do-not-call-numbers",
            json!({"added":1,"invalid":["private"]}),
        ),
        (
            "remove-do-not-call-numbers",
            json!({"removed":1,"invalid":["private"]}),
        ),
    ] {
        let out = campaign::result(name, data.clone()).unwrap();
        assert_eq!(out.exit, 1);
        assert_eq!(out.data, data);
        assert!(!out.human.contains("private"));
        assert!(campaign::result(name, json!({})).is_err());
    }
}

#[test]
fn campaign_export_refuses_clobber_and_unexpected_responses() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("report.csv");
    let download = || {
        campaign::export(
            &api,
            api.request("GET", &["campaigns", "id", "export"]).unwrap(),
            &path,
        )
    };
    fs::write(&path, "existing").unwrap();
    assert!(download().is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "existing");
    assert!(server.try_recv().unwrap().is_none());
    fs::remove_file(&path).unwrap();
    for (content, mime) in [("{}", "application/json"), ("", "text/csv")] {
        thread::scope(|s| {
            s.spawn(|| {
                server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .unwrap()
                    .respond(
                        Reply::from_string(content).with_header(
                            tiny_http::Header::from_bytes("Content-Type", mime).unwrap(),
                        ),
                    )
                    .unwrap();
            });
            assert!(download().is_err());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        });
    }
}

#[test]
fn campaign_filter_works_on_both_session_commands() {
    for mut args in [
        vec!["agent", "call", "list"],
        vec!["agent", "list-agent-sessions"],
    ] {
        args.extend(["--campaign-id", "demo", "--page-size", "1"]);
        let out = run_fixture(
            &args,
            &[(
                "GET",
                "/v1/agent/sessions?campaign_id=demo&page_size=1",
                200,
                json!({"sessions":[]}),
            )],
        )
        .unwrap();
        assert_eq!(out.data["sessions"], json!([]));
    }
}

#[test]
fn campaign_resume_reports_a_persistent_pause_even_on_http_success() {
    let data = json!({"status":"paused","pause_reason":"fixture"});
    let out = run_fixture(
        &["agent", "campaign", "resume", "demo", "--yes"],
        &[("POST", "/v1/agent/campaigns/demo/resume", 200, data.clone())],
    )
    .unwrap();
    assert_eq!(out.exit, 1);
    assert_eq!(out.data, data);
    assert!(out.human.contains("fixture"));
}

mod confirmation;

#[test]
fn deleted_sessions_remain_visible_with_the_original_timestamp() {
    for ts in ["2026-11-15T12:00:00Z", "2026-11-15T20:00:00+08:00"] {
        let row = json!({"session_id":"a","status":"completed","conversation_status":"deleted","deleted_at":ts});
        let out = output_for("get-agent-session", row.clone()).unwrap();
        assert!(out.human.contains("deleted") && out.human.contains(ts));
        assert_eq!(out.data["deleted_at"], ts);
        let list = output_for("list-agent-sessions", json!({"sessions":[row]})).unwrap();
        assert!(list.human.contains("deleted"));
    }
}

#[test]
fn web_knowledge_sources_validate_inputs_send_multipart_and_preserve_files() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("guide.md");
    fs::write(&doc, "# Guide\nHello").unwrap();
    let doc_path = doc.to_str().unwrap();
    let root = commands(Command::new("agent"));

    // Mutual exclusion, missing input, invalid URLs and file + daily/weekly fail before auth/network.
    for invalid in [
        vec!["agent", "create-knowledge-source"],
        vec![
            "agent",
            "create-knowledge-source",
            "--source",
            doc_path,
            "--url",
            "https://example.com/docs",
        ],
        vec!["agent", "create-knowledge-source", "--url", "   "],
        vec!["agent", "create-knowledge-source", "--url", "not a url"],
        vec![
            "agent",
            "create-knowledge-source",
            "--url",
            "ftp://example.com/file",
        ],
        vec![
            "agent",
            "create-knowledge-source",
            "--url",
            "file:///etc/hosts",
        ],
        vec![
            "agent",
            "create-knowledge-source",
            "--url",
            "mailto:user@example.com",
        ],
        vec!["agent", "create-knowledge-source", "--url", "https://"],
        vec![
            "agent",
            "create-knowledge-source",
            "--url",
            "https://example.com/docs",
            "--refresh-frequency",
            "hourly",
        ],
        vec![
            "agent",
            "create-knowledge-source",
            "--source",
            doc_path,
            "--refresh-frequency",
            "daily",
        ],
        vec![
            "agent",
            "create-knowledge-source",
            "--source",
            doc_path,
            "--refresh-frequency",
            "weekly",
        ],
        vec!["agent", "update-knowledge-source", "ks_1"],
        vec![
            "agent",
            "update-knowledge-source",
            "ks_1",
            "--source",
            doc_path,
            "--refresh-frequency",
            "daily",
        ],
        vec![
            "agent",
            "update-knowledge-source",
            "ks_1",
            "--refresh-frequency",
            "hourly",
        ],
    ] {
        let parsed = root.clone().try_get_matches_from(&invalid);
        if let Ok(m) = parsed {
            let (name, sub) = m.subcommand().unwrap();
            assert!(confirm::preflight(name, sub, false).is_err(), "{invalid:?}");
        }
    }

    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);

    // 1) Create web source with scheme-less URL, weekly refresh and extra fields.
    let create_op = operations()
        .iter()
        .find(|o| o.command == "create-knowledge-source")
        .unwrap();
    let parsed = root
        .clone()
        .try_get_matches_from([
            "agent",
            "create-knowledge-source",
            "--url",
            " example.com/docs ",
            "--refresh-frequency",
            "weekly",
            "--name",
            "Docs",
            "--description",
            "Public guide",
            "--folder-id",
            "root",
        ])
        .unwrap();
    let (_, m) = parsed.subcommand().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(req.method().as_str(), "POST");
            assert_eq!(req.url(), "/v1/agent/knowledge-sources");
            let mut raw = String::new();
            req.as_reader().read_to_string(&mut raw).unwrap();
            assert!(raw.contains("name=\"url\"\r\n\r\nexample.com/docs\r\n"));
            assert!(raw.contains("name=\"refresh_frequency\"\r\n\r\nweekly\r\n"));
            assert!(raw.contains("name=\"name\"\r\n\r\nDocs\r\n"));
            assert!(raw.contains("name=\"description\"\r\n\r\nPublic guide\r\n"));
            assert!(raw.contains("name=\"folder_id\"\r\n\r\nroot\r\n"));
            assert!(!raw.contains("name=\"source\""));
            req.respond(
                Reply::from_string(
                    json!({
                        "knowledge_source_id": "ks_web_1",
                        "source_url": "https://example.com/docs",
                        "refresh_frequency": "weekly"
                    })
                    .to_string(),
                )
                .with_status_code(201),
            )
            .unwrap();
        });
        let out = dispatch(&api, "create-knowledge-source", m, Some(create_op)).unwrap();
        assert_eq!(out.data["knowledge_source_id"], "ks_web_1");
        assert_eq!(out.data["refresh_frequency"], "weekly");
    });

    // 2) File creation still sends multipart file and accepts --refresh-frequency off.
    let parsed = root
        .clone()
        .try_get_matches_from([
            "agent",
            "create-knowledge-source",
            "--source",
            doc_path,
            "--refresh-frequency",
            "off",
            "--agent-id",
            "agent_1",
        ])
        .unwrap();
    let (_, m) = parsed.subcommand().unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            let mut raw = String::new();
            req.as_reader().read_to_string(&mut raw).unwrap();
            assert!(raw.contains("name=\"source\"") && raw.contains("# Guide"));
            assert!(raw.contains("name=\"refresh_frequency\"\r\n\r\noff\r\n"));
            assert!(raw.contains("name=\"agent_id\"\r\n\r\nagent_1\r\n"));
            assert!(!raw.contains("name=\"url\""));
            req.respond(
                Reply::from_string(r#"{"knowledge_source_id":"ks_file_1"}"#).with_status_code(201),
            )
            .unwrap();
        });
        let out = dispatch(&api, "create-knowledge-source", m, Some(create_op)).unwrap();
        assert_eq!(out.data["knowledge_source_id"], "ks_file_1");
    });

    // 3) Update refresh_frequency (daily/weekly/off) and file replacement without extra fields.
    let update_op = operations()
        .iter()
        .find(|o| o.command == "update-knowledge-source")
        .unwrap();
    for freq in ["daily", "weekly", "off"] {
        let parsed = root
            .clone()
            .try_get_matches_from([
                "agent",
                "update-knowledge-source",
                "ks_web_1",
                "--refresh-frequency",
                freq,
                "--name",
                "Renamed",
            ])
            .unwrap();
        let (_, m) = parsed.subcommand().unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.method().as_str(), "PATCH");
                assert_eq!(req.url(), "/v1/agent/knowledge-sources/ks_web_1");
                let mut raw = String::new();
                req.as_reader().read_to_string(&mut raw).unwrap();
                assert!(raw.contains(&format!("name=\"refresh_frequency\"\r\n\r\n{freq}\r\n")));
                assert!(raw.contains("name=\"name\"\r\n\r\nRenamed\r\n"));
                assert!(!raw.contains("name=\"source\""));
                req.respond(Reply::from_string(
                    json!({"knowledge_source_id":"ks_web_1","refresh_frequency":freq}).to_string(),
                ))
                .unwrap();
            });
            let out = dispatch(&api, "update-knowledge-source", m, Some(update_op)).unwrap();
            assert_eq!(out.data["refresh_frequency"], freq);
        });
    }
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn knowledge_source_create_handles_409_and_429_without_retrying() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let root = commands(Command::new("agent"));
    let create_op = operations()
        .iter()
        .find(|o| o.command == "create-knowledge-source")
        .unwrap();
    let parsed = root
        .try_get_matches_from([
            "agent",
            "create-knowledge-source",
            "--url",
            "https://example.com/docs",
        ])
        .unwrap();
    let (_, m) = parsed.subcommand().unwrap();

    // 409 duplicate URL surfaces existing knowledge_source_id and never retries.
    thread::scope(|scope| {
        scope.spawn(|| {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            req.respond(
                Reply::from_string(
                    json!({
                        "status": 409,
                        "message": "Knowledge source already exists for this URL",
                        "reason": "knowledge_source_url_exists",
                        "knowledge_source_id": "ks_existing_99"
                    })
                    .to_string(),
                )
                .with_status_code(409)
                .with_header(tiny_http::Header::from_bytes("x-request-id", "req-409").unwrap()),
            )
            .unwrap();
        });
        let err = dispatch(&api, "create-knowledge-source", m, Some(create_op))
            .err()
            .unwrap();
        let (exit, raw) = crate::format_failure(&err, true);
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(exit, 1);
        assert_eq!(parsed["error"]["http_status"], 409);
        assert_eq!(parsed["error"]["retryable"], false);
        assert_eq!(
            parsed["error"]["upstream_code"],
            "knowledge_source_url_exists"
        );
        assert_eq!(parsed["error"]["request_id"], "req-409");
        assert_eq!(parsed["error"]["knowledge_source_id"], "ks_existing_99");
        let msg = parsed["error"]["message"].as_str().unwrap();
        assert!(msg.contains("ks_existing_99") && msg.contains("get-knowledge-source"));
    });
    assert!(server.try_recv().unwrap().is_none());

    // Unrelated conflicts and untrusted IDs must not produce a suggested command.
    for (reason, id) in [
        ("other", "ks_unrelated"),
        ("knowledge_source_url_exists", "ks_invalid && example"),
        ("knowledge_source_url_exists", "--help"),
    ] {
        thread::scope(|scope| {
            scope.spawn(|| {
                let req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                req.respond(
                    Reply::from_string(
                        json!({"reason": reason, "knowledge_source_id": id, "message": "Conflict"})
                            .to_string(),
                    )
                    .with_status_code(409),
                )
                .unwrap();
            });
            let err = dispatch(&api, "create-knowledge-source", m, Some(create_op))
                .err()
                .unwrap();
            let (_, text) = crate::format_failure(&err, true);
            let parsed: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(parsed["error"]["http_status"], 409);
            assert!(parsed["error"].get("knowledge_source_id").is_none());
            assert!(!text.contains("get-knowledge-source"));
        });
    }

    // 429 rate limit preserves Retry-After, advises waiting, and never retries automatically.
    thread::scope(|scope| {
        scope.spawn(|| {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            req.respond(
                Reply::from_string(
                    json!({"status": 429, "message": "Rate limit exceeded", "reason": "rate_limited"})
                        .to_string(),
                )
                .with_status_code(429)
                .with_header(tiny_http::Header::from_bytes("Retry-After", "15").unwrap())
                .with_header(tiny_http::Header::from_bytes("x-request-id", "req-429").unwrap()),
            )
            .unwrap();
        });
        let err = dispatch(&api, "create-knowledge-source", m, Some(create_op))
            .err()
            .unwrap();
        let (exit, raw) = crate::format_failure(&err, true);
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(exit, 5);
        assert_eq!(parsed["error"]["http_status"], 429);
        assert_eq!(parsed["error"]["retry_after"], "15");
        assert_eq!(parsed["error"]["request_id"], "req-429");
        let msg = parsed["error"]["message"].as_str().unwrap();
        assert!(msg.contains("120/minute") && msg.contains("list-knowledge-sources"));
    });
    assert!(server.try_recv().unwrap().is_none());
}

#[test]
fn campaign_timezone_updates_and_contact_resolved_timezone_round_trip() {
    let server = Server::http("127.0.0.1:0").unwrap();
    let api = local(&server);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("campaign.json");
    let update_op = operations()
        .iter()
        .find(|o| o.command == "update-campaign")
        .unwrap();

    // Paused DST calling_hours update, running excluded_dates-only update, and null calling_hours.
    let cases = [
        (
            json!({
                "calling_hours": {
                    "timezone": "America/New_York",
                    "contact_timezone": "infer",
                    "windows": [{"days": ["mon", "tue"], "start": "09:00", "end": "17:00"}],
                    "excluded_dates": ["2027-03-14", "2027-11-07"]
                }
            }),
            json!({
                "id": "camp_1",
                "status": "paused",
                "calling_hours": {"timezone": "America/New_York", "contact_timezone": "infer"},
                "next_call": {"at": "2027-03-15T13:00:00Z", "callback": false, "reason": "calling_hours", "timezone": "America/New_York"}
            }),
        ),
        (
            json!({"calling_hours": {"timezone": "America/New_York", "excluded_dates": ["2027-07-04"]}}),
            json!({
                "id": "camp_1",
                "status": "running",
                "next_call": {"at": "2027-07-05T13:00:00Z", "callback": false, "reason": "scheduled", "timezone": null}
            }),
        ),
        (
            json!({"calling_hours": null}),
            json!({
                "id": "camp_1",
                "status": "paused",
                "calling_hours": null,
                "next_call": null
            }),
        ),
    ];
    for (body, reply) in cases {
        fs::write(&path, body.to_string()).unwrap();
        let parsed = commands(Command::new("agent"))
            .try_get_matches_from([
                "agent",
                "campaign",
                "update",
                "camp_1",
                "--body",
                path.to_str().unwrap(),
            ])
            .unwrap();
        let (name, m) = phone::resolve(&parsed).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| {
                let mut req = server
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap();
                assert_eq!(req.method().as_str(), "PATCH");
                assert_eq!(req.url(), "/v1/agent/campaigns/camp_1");
                assert_eq!(
                    serde_json::from_reader::<_, Value>(req.as_reader()).unwrap(),
                    body
                );
                req.respond(Reply::from_string(reply.to_string())).unwrap();
            });
            let out = dispatch(&api, name, m, Some(update_op)).unwrap();
            assert_eq!(out.data, reply);
        });
    }

    // Contact responses preserve resolved_timezone (both populated and null).
    for tz in [json!("America/Chicago"), Value::Null] {
        let contact = json!({"id": "c1", "to_number": "+13125550100", "resolved_timezone": tz});
        let out = run_fixture(
            &["agent", "campaign", "contact", "camp_1", "c1"],
            &[(
                "GET",
                "/v1/agent/campaigns/camp_1/contacts/c1",
                200,
                contact.clone(),
            )],
        )
        .unwrap();
        assert_eq!(out.data["resolved_timezone"], tz);
    }
}

#[test]
fn transfer_export_strips_readonly_knowledge_snapshots_including_follows_latest() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("transfer.json");
    export_fixture(
        file.to_str().unwrap(),
        "--draft",
        json!({
            "agent_id": "demo",
            "voice": {"engine": "live3", "live3_fallback": "none"},
            "knowledge_base": {
                "enabled": true,
                "knowledge_source_ids": ["ks_1"],
                "knowledge_sources": [
                    {"knowledge_source_id": "ks_1", "follows_latest": true, "content": "private"}
                ]
            }
        }),
    )
    .unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        saved["transfer"]["body"]["config"]["voice"]["live3_fallback"],
        "none"
    );
    assert!(
        saved["transfer"]["body"]["config"]["knowledge_base"]
            .get("knowledge_sources")
            .is_none()
    );
    assert_eq!(
        saved["transfer"]["dependencies"]["/knowledge_base/knowledge_source_ids/0"]["kind"],
        "knowledge"
    );
}

#[test]
fn language_conflict_is_actionable_without_showing_private_values() {
    let err = run_fixture(
        &["agent", "publish", "demo", "--yes"],
        &[(
            "POST",
            "/demo/publish",
            422,
            json!({
                "reason":"incompatible_languages", "message":"private upstream detail",
                "problems":[{"language":"es","blocker":"private voice ID"}]
            }),
        )],
    )
    .err()
    .unwrap();
    let (exit, raw) = crate::format_failure(&err, true);
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    let e = &parsed["error"];
    assert_eq!(exit, 1);
    assert_eq!(e["upstream_code"], "incompatible_languages");
    assert_eq!(e["retryable"], false);
    assert!(
        e["next_action"]
            .as_str()
            .unwrap()
            .contains("additional_voices")
    );
    assert!(
        crate::format_failure(&err, false)
            .1
            .contains("Never redial")
    );
    assert!(!raw.contains("private"));
}

#[test]
fn live3_refusal_preserves_only_known_reasons() {
    let body = json!({
        "reason":"live3_setup_unsupported", "message":"private upstream text",
        "mismatches":[
            {"reason":"invalid_config", "detail":"private voice"},
            {"reason":"unsupported_language","message":"private language"},
            {"reason":"invalid_config"}, {"reason":"private future reason"}, null
        ]
    });
    let err = run_fixture(
        &["agent", "publish", "demo", "--yes"],
        &[("POST", "/demo/publish", 422, body)],
    )
    .err()
    .unwrap();
    let (exit, raw) = crate::format_failure(&err, true);
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    let e = &parsed["error"];
    assert_eq!(exit, 1);
    assert_eq!(e["http_status"], 422);
    assert_eq!(e["retryable"], false);
    assert_eq!(e["request_id"], "fixture-id");
    assert_eq!(e["code"], "request_failed");
    assert_eq!(e["upstream_code"], "live3_setup_unsupported");
    assert_eq!(
        e["reasons"],
        json!(["unsupported_language", "invalid_config"])
    );
    assert!(e["next_action"].as_str().unwrap().contains("Never redial"));
    let human = crate::format_failure(&err, false).1;
    assert!(human.contains("language") && human.contains("voice"));
    assert!(!human.contains("private") && !raw.contains("private"));
}

#[test]
fn live3_call_rejection_with_unknown_details_stays_private() {
    let body = json!({
        "reason":"live3_setup_unsupported", "message":"private +12025550123",
        "mismatches":[{"reason":"private future reason", "detail":"private voice"}]
    });
    let err = run_fixture(
        &[
            "agent",
            "call",
            "start",
            "--agent",
            "demo",
            "--from-number-id",
            "line",
            "--to",
            "+12025550123",
            "--yes",
        ],
        &[("POST", "/v1/agent/phone-calls", 422, body)],
    )
    .err()
    .unwrap();
    let (exit, raw) = crate::format_failure(&err, true);
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    let e = &parsed["error"];
    assert_eq!(exit, 1);
    assert_eq!(e["upstream_code"], "live3_setup_unsupported");
    assert_eq!(e["retryable"], false);
    assert!(e.get("reasons").is_none());
    assert!(e["next_action"].as_str().unwrap().contains("Never redial"));
    assert!(!raw.contains("private") && !raw.contains("12025550123"));
}

#[test]
fn live3_session_refusal_is_distinct_from_a_fallback() {
    let mut row = json!({"session_id":"demo", "status":"failed", "engine_refusal":{
        "from":{"engine":"live3"}, "reason":"engine_unavailable", "message":"private detail"
    }});
    let out = run_fixture(
        &["agent", "call", "get", "demo"],
        &[("GET", "/v1/agent/sessions/demo", 200, row.clone())],
    )
    .unwrap();
    assert!(out.human.contains("workspace") && out.human.contains("Never redial"));
    assert!(!out.human.contains("private"));
    assert_eq!(out.data, row);
    row["engine_fallbacks"] = json!([row["engine_refusal"].clone()]);
    row["engine_refusal"] = Value::Null;
    assert!(
        !output_for("get-agent-session", row)
            .unwrap()
            .human
            .contains("Never redial")
    );
}

#[test]
fn campaign_report_preserves_server_quote_and_distinguishes_funnel_counts() {
    for (calls, amount) in [(2, "0.0060"), (0, "0.0000")] {
        let report = json!({
            "called":2, "answered":2,"not_answered":[],
            "outcomes":{"outdated":{"calls":calls,"rate_usd":"0.0030","amount_usd":amount},
                "funnels":[{"steps":[{"id":"lead","name":"Lead\nnext","contacts":2},{"id":"sale","name":"Sale","contacts":1}]}],
                "others":[],"other":0,"do_not_call":0}
        });
        let out = run_fixture(
            &["agent", "campaign", "report", "demo"],
            &[(
                "GET",
                "/v1/agent/campaigns/demo/report",
                200,
                report.clone(),
            )],
        )
        .unwrap();
        assert_eq!(out.data, report);
        assert!(
            out.human
                .contains(&format!("{calls} calls × USD 0.0030 = USD {amount}"))
        );
        assert!(out.human.contains("step or later"));
        assert!(!out.human.contains("Lead\nnext"));
        assert!(out.human.contains("(lead)  2"));
    }
    assert!(
        commands(Command::new("agent"))
            .try_get_matches_from(["agent", "campaign", "rejudge", "demo"])
            .is_err()
    );
}

#[test]
fn campaign_contact_filters_use_distinct_query_parameters() {
    for (flag, field) in [("--outcome", "outcome"), ("--funnel-step", "funnel_step")] {
        let path = format!("/v1/agent/campaigns/demo/contacts?{field}=lead");
        let out = run_fixture(
            &["agent", "campaign", "contacts", "demo", flag, "lead"],
            &[("GET", &path, 200, json!({"contacts":[]}))],
        )
        .unwrap();
        assert_eq!(out.data["contacts"], json!([]));
    }
}

#[test]
fn campaign_report_accepts_an_empty_campaign_and_keeps_permission_errors() {
    let report = json!({
        "called": 0, "answered": 0, "not_answered": [],
        "outcomes": {
            "outdated": {"calls": 0, "rate_usd": "0.003", "amount_usd": "0"},
            "funnels": [], "others": [], "other": 0, "do_not_call": 0
        }
    });
    let args = ["agent", "campaign", "report", "demo"];
    let path = "/v1/agent/campaigns/demo/report";
    let out = run_fixture(&args, &[("GET", path, 200, report)]).unwrap();
    assert!(out.human.contains("Contacts called: 0  Answered: 0"));
    assert!(out.human.contains("USD 0.003 = USD 0"));
    for code in [403, 404] {
        let result = run_fixture(
            &args,
            &[("GET", path, code, json!({"detail": "Unavailable"}))],
        );
        assert!(result.is_err());
    }
}
