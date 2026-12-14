use super::*;
use crate::catalog::find;
use clap::{Parser, Subcommand};
use std::{io::Write, time::Duration};
use tiny_http::{Response, Server};

#[derive(Parser)]
struct TestCli {
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    Call(Call),
}

fn args(arguments: &[&str]) -> (Call, Value) {
    let Action::Call(call) =
        TestCli::try_parse_from(["fa", "call"].into_iter().chain(arguments.iter().copied()))
            .unwrap()
            .action;
    let ops: Vec<Value> =
        serde_json::from_str(include_str!("../../../data/operations.json")).unwrap();
    let op = find(&ops, &call.method, &call.path).unwrap().clone();
    (call, op)
}

fn exchange(
    arguments: &[&str],
    expect: impl FnOnce(&mut tiny_http::Request) + Send,
    status: u16,
    body: &str,
) -> Result<Output> {
    let (call, op) = args(arguments);
    let server = Server::http("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}", server.server_addr())).unwrap();
    let key = call.use_api_key;
    let client = Client::builder().no_proxy().build().unwrap();
    std::thread::scope(|s| {
        let handler = s.spawn(move || {
            let mut req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .expect("request");
            assert_eq!(
                req.headers()
                    .iter()
                    .find(|h| h.field.equiv("Authorization"))
                    .map(|h| h.value.as_str()),
                key.then_some("Bearer fixture-key")
            );
            expect(&mut req);
            req.respond(Response::from_string(body).with_status_code(status))
                .unwrap();
        });
        let out = call.call_at(&op, &client, url, || {
            assert!(key);
            Ok("fixture-key".into())
        });
        handler.join().unwrap();
        out
    })
}

#[test]
fn audit_scope_and_pagination() {
    let begin = exchange(
        &[
            "GET",
            "/v1/audit-logs",
            "--use-api-key",
            "--query",
            "limit=1",
        ],
        |r| assert_eq!(r.url(), "/v1/audit-logs?limit=1"),
        200,
        r#"{"items":[{"id":"event-1"}],"has_more":true,"next_cursor":"x/+=="}"#,
    )
    .unwrap();
    let cursor = format!("cursor={}", begin.data["next_cursor"].as_str().unwrap());
    let end = exchange(
        &["GET", "/v1/audit-logs", "--use-api-key", "--query", &cursor],
        |r| assert_eq!(r.url(), "/v1/audit-logs?cursor=x%2F%2B%3D%3D"),
        200,
        r#"{"items":[],"has_more":false,"next_cursor":"y"}"#,
    )
    .unwrap();
    assert_eq!(end.data["next_cursor"], "y");
    let err = exchange(
        &["GET", "/v1/audit-logs", "--use-api-key"],
        |_| {},
        403,
        "{}",
    )
    .err()
    .unwrap();
    assert_eq!(err.downcast_ref::<crate::Failure>().unwrap().3, Some(403));
}

#[test]
fn public_list_encodes_repeated_parameters() {
    exchange(
        &[
            "GET", "/model", "--query", "tag=calm", "--query", "tag=warm",
        ],
        |r| assert_eq!(r.url(), "/model?tag=calm&tag=warm"),
        200,
        r#"{"items":[]}"#,
    )
    .unwrap();
}

#[test]
fn wallet_uses_selected_path_and_key() {
    exchange(
        &[
            "GET",
            "/wallet/{user_id}/package",
            "--param",
            "user_id=self",
            "--use-api-key",
        ],
        |r| assert_eq!(r.url(), "/wallet/self/package"),
        200,
        "{}",
    )
    .unwrap();
}

#[test]
fn token_mint_and_anonymous_revocation_submit_once() {
    for (path, data, status, body, flag) in [
        (
            "/v1/auth/tokens",
            r#"{"scopes":["tts:write"]}"#,
            201,
            r#"{"token":"fixture"}"#,
            "--use-api-key",
        ),
        (
            "/apikey/revoke",
            r#"{"credentials":["fixture"]}"#,
            202,
            "",
            "--yes",
        ),
    ] {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(data.as_bytes()).unwrap();
        let out = exchange(
            &["POST", path, flag, "--body", file.path().to_str().unwrap()],
            |r| {
                let mut received = String::new();
                r.as_reader().read_to_string(&mut received).unwrap();
                assert_eq!(r.method().as_str(), "POST");
                assert_eq!(received, data);
            },
            status,
            body,
        )
        .unwrap();
        if status == 202 {
            assert_eq!(out.data["http_status"], 202);
        } else {
            assert_eq!(out.data["token"], "fixture");
        }
    }
}

#[test]
fn multipart_transmits_binary_samples_and_text() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    file.write_all(b"fixture-wave").unwrap();
    let upload = format!("voices={}", file.path().display());
    exchange(
        &[
            "POST",
            "/model",
            "--use-api-key",
            "--file",
            &upload,
            "--field",
            "title=Sample",
            "--field",
            "type=tts",
            "--field",
            "train_mode=fast",
        ],
        |r| {
            let mut received = String::new();
            r.as_reader().read_to_string(&mut received).unwrap();
            assert!(
                received.contains("name=\"voices\"")
                    && received.contains("fixture-wave")
                    && received.contains("Sample")
            );
        },
        201,
        r#"{"_id":"sample"}"#,
    )
    .unwrap();
}

#[test]
fn invalid_input_and_protected_operations_stop_before_dispatch() {
    for (arguments, code) in [
        (
            &["DELETE", "/v1/agent/agents/{agent_id}", "--yes"][..],
            "dedicated_command",
        ),
        (&["POST", "/v1/tts"], "dedicated_command"),
        (&["POST", "/apikey/revoke"], "invalid_input"),
        (
            &[
                "GET",
                "/wallet/{user_id}/package",
                "--param",
                "user_id=../other",
            ],
            "invalid_input",
        ),
        (&["GET", "/wallet/{user_id}/package"], "invalid_input"),
        (
            &["GET", "/v1/audit-logs", "--header", "authorization=other"],
            "invalid_input",
        ),
        (
            &["GET", "/v1/audit-logs", "--query", "invalid=1"],
            "invalid_input",
        ),
        (
            &[
                "GET",
                "/v1/audit-logs",
                "--query",
                "limit=1",
                "--query",
                "limit=2",
            ],
            "invalid_input",
        ),
        (&["GET", "/v1/audit-logs"], "api_key_required"),
        (
            &["POST", "/v1/auth/tokens", "--use-api-key"],
            "invalid_input",
        ),
        (
            &["POST", "/model", "--field", "title=test"],
            "invalid_input",
        ),
    ] {
        let (call, op) = args(arguments);
        let err = call
            .call_at(
                &op,
                &Client::new(),
                Url::parse("http://127.0.0.1:1").unwrap(),
                || panic!("unexpected key access"),
            )
            .err()
            .unwrap();
        assert_eq!(err.downcast_ref::<crate::Failure>().unwrap().0, code);
    }
}

#[test]
fn every_general_operation_dispatches_its_template_and_propagates_errors() {
    let ops: Vec<Value> =
        serde_json::from_str(include_str!("../../../data/operations.json")).unwrap();
    for op in ops {
        let method = op["method"].as_str().unwrap();
        let path = op["path"].as_str().unwrap();
        let mapping = route(method, path, &op).unwrap();
        if !mapping.api_call {
            continue;
        }
        let mut arguments = vec![method.to_owned(), path.to_owned()];
        let mut expanded = path.to_owned();
        for p in op["parameters"].as_array().unwrap() {
            let name = p["name"].as_str().unwrap();
            if p["in"] == "path" {
                arguments.extend(["--param".to_owned(), format!("{name}=fixture")]);
                expanded = expanded.replace(&format!("{{{name}}}"), "fixture");
            } else if p["required"] == true {
                arguments.extend([
                    format!("--{}", p["in"].as_str().unwrap()),
                    format!("{name}=fixture"),
                ]);
            }
        }
        if mapping.credential != Access::Public {
            arguments.push("--use-api-key".into());
        }
        if method == "DELETE" || path == "/apikey/revoke" {
            arguments.push("--yes".into());
        }
        let mut file = tempfile::NamedTempFile::new().unwrap();
        if op["body_required"] == true {
            let mut body = json!({});
            for field in op["input"]["application/json"]["required"]
                .as_array()
                .unwrap()
            {
                body[field.as_str().unwrap()] = json!("fixture");
            }
            serde_json::to_writer(&mut file, &body).unwrap();
            arguments.extend(["--body".into(), file.path().to_str().unwrap().into()]);
        }
        let args: Vec<_> = arguments.iter().map(String::as_str).collect();
        let status = op["responses"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .find(|code| code.starts_with('2'))
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let receipt = if [202, 204].contains(&status) {
            ""
        } else {
            "{}"
        };
        exchange(
            &args,
            |r| {
                assert_eq!(r.method().as_str(), method);
                assert_eq!(r.url().split('?').next(), Some(expanded.as_str()));
            },
            status,
            receipt,
        )
        .unwrap();
        let err = exchange(&args, |_| {}, 429, "{}").err().unwrap();
        assert_eq!(err.downcast_ref::<crate::Failure>().unwrap().3, Some(429));
    }
}

#[test]
fn named_audit_and_token_arguments_match_public_requests() {
    let crate::Command::Audit {
        action: crate::AuditCommand::List(audit),
    } = crate::Cli::try_parse_from([
        "fa",
        "audit",
        "list",
        "--limit",
        "8",
        "--cursor",
        "after=8",
        "--use-api-key",
    ])
    .unwrap()
    .command
    else {
        panic!("expected audit list")
    };
    let call = audit.into_call();
    let ops: Vec<Value> =
        serde_json::from_str(include_str!("../../../data/operations.json")).unwrap();
    let request = |call: &Call| {
        let op = find(&ops, &call.method, &call.path).unwrap();
        call.request(
            op,
            &Client::new(),
            Url::parse("https://example.test").unwrap(),
        )
        .unwrap()
        .build()
        .unwrap()
    };
    let r = request(&call);
    assert!(call.use_api_key);
    assert_eq!(r.method(), "GET");
    assert_eq!(r.url().path(), "/v1/audit-logs");
    assert!(
        r.url()
            .query_pairs()
            .any(|(k, v)| k == "cursor" && v == "after=8")
    );
    assert!(r.url().query_pairs().any(|(k, v)| k == "limit" && v == "8"));

    let crate::Command::Auth {
        action: crate::Auth::Token {
            action: crate::TokenCommand::Mint(mint),
        },
    } = crate::Cli::try_parse_from([
        "fa",
        "auth",
        "token",
        "mint",
        "--use-api-key",
        "--json",
        "--scope",
        "tts:write",
        "--scope",
        "stt:write",
        "--ttl-seconds",
        "90",
        "--allowed-origin",
        "https://example.test",
        "--allowed-origin",
        "https://other.test",
        "--max-session-duration-seconds",
        "120",
        "--end-user-id",
        "app-user",
    ])
    .unwrap()
    .command
    else {
        panic!("expected token mint")
    };
    let r = request(&mint.into_call());
    assert_eq!(r.method(), "POST");
    assert_eq!(r.url().path(), "/v1/auth/tokens");
    assert_eq!(
        serde_json::from_slice::<Value>(r.body().unwrap().as_bytes().unwrap()).unwrap(),
        json!({
            "scopes":["tts:write","stt:write"], "single_use":true, "ttl_seconds":90, "max_session_duration_seconds":120,
            "allowed_origins":["https://example.test","https://other.test"], "end_user_id":"app-user"
        })
    );
}

#[test]
fn human_formatters_render_billing_plan_and_audit_logs_cleanly() {
    let plan = format_plan(&json!({
        "type": "pro",
        "balance": 12000,
        "total": 50000,
        "finished_at": "2027-01-01T00:00:00Z"
    }));
    assert!(plan.contains("Plan: pro") && plan.contains("Balance: 12000") && !plan.contains('{'));

    let audit = format_audit(&json!({
        "items": [{"id":"ev-1","created_at":"2026-12-09T00:00:00Z","category":"auth","action":"login","outcome":"success"}],
        "next_cursor": "cur-2"
    }));
    assert!(
        audit.contains("auth.login")
            && audit.contains("success")
            && audit.contains("Next cursor: cur-2")
            && !audit.contains('{')
    );
}
