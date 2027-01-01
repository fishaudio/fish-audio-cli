use serde_json::Value;
use std::process::Command;

#[test]
fn both_names_share_the_same_interface() {
    let dir = tempfile::tempdir().unwrap();
    let program = env!("CARGO_BIN_EXE_fishaudio");
    let alias = dir
        .path()
        .join(format!("fa{}", std::env::consts::EXE_SUFFIX));
    #[cfg(unix)]
    std::os::unix::fs::symlink(program, &alias).unwrap();
    #[cfg(windows)]
    {
        let installed = dir.path().join("fishaudio.exe");
        std::fs::copy(program, &installed).unwrap();
        std::fs::hard_link(installed, &alias).unwrap();
    }
    for args in [
        vec!["--version"],
        vec!["auth", "--help"],
        vec!["tts", "--help"],
        vec!["play", "--help"],
        vec!["doctor", "audio", "--help"],
        vec!["tts", "models", "--help"],
        vec!["asr", "models", "--help"],
        vec!["models", "--help"],
        vec!["models", "get", "--help"],
        vec!["voice", "wait", "--help"],
        vec!["agent", "get-live-config", "--help"],
        vec!["agent", "get-agent-version", "--help"],
        vec!["agent", "publish", "--help"],
        vec!["agent", "export", "--help"],
        vec!["agent", "import", "--help"],
        vec!["agent", "call", "start", "--help"],
        vec!["voice", "list", "--help"],
        vec!["voice", "design", "--help"],
        vec!["voice", "create", "--help"],
        vec!["--json", "api", "list"],
    ] {
        let a = Command::new(&alias).args(&args).output().unwrap();
        let b = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(&args)
            .output()
            .unwrap();
        assert!(a.status.success() && b.status.success());
        if args.contains(&"--help") {
            let short = String::from_utf8(a.stdout).unwrap();
            let full = String::from_utf8(b.stdout).unwrap();
            let suffix = std::env::consts::EXE_SUFFIX;
            let mut usage = short;
            for prefix in ["Usage: ", "\n       "] {
                usage = usage.replace(
                    &format!("{prefix}fa{suffix} "),
                    &format!("{prefix}fishaudio{suffix} "),
                );
            }
            assert_eq!(usage, full);
        } else {
            assert_eq!(a.stdout, b.stdout);
        }
        assert!(a.stderr.is_empty() && b.stderr.is_empty());
    }
}

#[test]
fn play_rejects_invalid_local_files_without_credentials() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("empty.wav"), []).unwrap();
    std::fs::write(dir.path().join("bad.mp3"), b"This is a text file").unwrap();
    for file in ["missing.wav", ".", "empty.wav", "bad.mp3"] {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(dir.path())
            .env_remove("FISH_API_KEY")
            .env("FISHAUDIO_CONFIG_DIR", dir.path().join("config"))
            .args(["play", file, "--json"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{file}");
        assert!(result.stdout.is_empty());
        let error: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(error["error"]["code"], "invalid_input");
        assert!(error["error"]["message"].as_str().unwrap().contains(file));
    }
    assert!(!dir.path().join("config").exists());
}

#[cfg(unix)]
#[test]
fn play_waits_for_the_player_and_reports_its_result() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("样音 01.mp3");
    std::fs::write(&file, include_bytes!("fixtures/tone.mp3")).unwrap();
    let player = dir.path().join(if cfg!(target_os = "macos") {
        "afplay"
    } else {
        "ffplay"
    });
    std::fs::write(
        &player,
        "#!/bin/sh\nfor file do :; done\nprintf '%s' \"$file\" > received\necho player-output\nexit \"$PLAYER_EXIT\"\n",
    ).unwrap();
    std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o755)).unwrap();
    let run = |status: &str| {
        Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(dir.path())
            .env("PATH", dir.path())
            .env("PLAYER_EXIT", status)
            .env_remove("FISH_API_KEY")
            .env("FISHAUDIO_CONFIG_DIR", dir.path().join("config"))
            .args(["play", "样音 01.mp3", "--json"])
            .output()
            .unwrap()
    };
    let success = run("0");
    assert!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    let receipt: Value = serde_json::from_slice(&success.stdout).unwrap();
    assert_eq!(receipt["played"], true);
    assert_eq!(receipt["path"], "样音 01.mp3");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("received")).unwrap(),
        file.canonicalize().unwrap().to_str().unwrap()
    );
    let failure = run("1");
    assert_eq!(failure.status.code(), Some(1));
    assert!(failure.stdout.is_empty());
    let error: Value = serde_json::from_slice(&failure.stderr).unwrap();
    assert_eq!(error["error"]["code"], "playback_failed");
    assert!(!dir.path().join("config").exists());
}

#[test]
fn invalid_design_receipts_fail_before_upload() {
    let dir = tempfile::tempdir().unwrap();
    let receipt = dir.path().join("design.json");
    for (data, message) in [
        (r#"{"output":"sample.wav"}"#, "no candidate signature"),
        (
            r#"{"output":"sample.wav","signature":"  "}"#,
            "no candidate signature",
        ),
        (r#"{"signature":"signed"}"#, "no WAV path"),
        (
            r#"{"output":"missing.wav","signature":"signed"}"#,
            "Cannot read the original design WAV",
        ),
    ] {
        std::fs::write(&receipt, data).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(dir.path())
            .args([
                "voice",
                "create",
                "--title",
                "example",
                "--from-design",
                "design.json",
                "--use-api-key",
                "--json",
            ])
            .env_remove("FISH_API_KEY")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        let err: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(err["error"]["code"], "invalid_input");
        assert!(err["error"]["message"].as_str().unwrap().contains(message));
    }
}

#[test]
fn every_listed_operation_can_be_inspected() {
    let binary = env!("CARGO_BIN_EXE_fishaudio");
    let list = Command::new(binary)
        .args(["api", "list", "--json"])
        .output()
        .unwrap();
    let ops: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert!(
        ops.iter()
            .any(|op| op["path"] == "/v1/tts" && op["method"] == "POST")
    );
    for op in ops {
        let result = Command::new(binary)
            .args([
                "api",
                "show",
                op["method"].as_str().unwrap(),
                op["path"].as_str().unwrap(),
                "--json",
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap(), op);
    }
}

#[test]
fn unknown_operation_reports_a_machine_readable_usage_error() {
    let out = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
        .args(["api", "show", "get", "/missing", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"],
        "unknown_operation"
    );
}

#[test]
fn headless_commands_with_a_missing_key_report_a_credential_error() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["billing", "balance"],
        vec!["tts", "hello", "-o", "headless.mp3"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(args)
            .args(["--use-api-key", "--json"])
            .env_remove("FISH_API_KEY")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert!(out.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"],
            "api_key_required"
        );
    }
    assert!(dir.path().read_dir().unwrap().next().is_none());
}

#[cfg(unix)]
#[test]
fn signed_out_commands_use_the_home_directory_and_leave_previous_audio_alone() {
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let old_audio = home.path().join("speech.mp3");
    fs::write(&old_audio, b"earlier generation").unwrap();
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("FISH_API_KEY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    for args in [&["auth", "status"][..], &["billing", "balance"]] {
        let result = invoke(args);
        assert_eq!(result.status.code(), Some(3));
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
            "login_required"
        );
    }
    #[cfg(target_os = "macos")]
    for _ in 0..2 {
        let result = invoke(&["tts", "hello", "--play"]);
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
            "login_required"
        );
    }
    let result = invoke(&["tts", "hello", "-o", "speech.mp3"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
        "output_exists"
    );
    assert_eq!(fs::read(old_audio).unwrap(), b"earlier generation");
    let token_file = home.path().join(".fishaudio/auth.json");
    fs::write(&token_file, b"fixture").unwrap();
    assert!(invoke(&["auth", "logout"]).status.success());
    assert!(!token_file.exists());
}

#[test]
fn tts_inputs_and_stdout_errors_are_checked_before_synthesis() {
    use std::{io::Write, process::Stdio};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("script.txt"), "你好").unwrap();
    std::fs::write(dir.path().join("invalid.txt"), [0xff]).unwrap();
    for (args, input, expected) in [
        (vec!["--file", "script.txt"], "", "api_key_required"),
        (vec!["--stdin"], "一段测试", "api_key_required"),
        (vec![], "一段测试", "api_key_required"),
        (vec!["--file", "missing"], "", "invalid_input"),
        (vec!["--file", "invalid.txt"], "", "invalid_input"),
        (vec!["--stdin"], "   ", "invalid_input"),
        (vec!["--live", "--stdin"], "   ", "invalid_input"),
        (vec!["--live", "--file", "invalid.txt"], "", "invalid_input"),
        (vec!["--live", "--file", "missing"], "", "invalid_input"),
        (vec!["--live", "--stdin"], "你好", "api_key_required"),
        (
            vec!["--timestamps", "hello", "-o", "-"],
            "",
            "output_conflict",
        ),
        (
            vec!["hello", "--model", "s3-pro-free", "--latency", "low"],
            "",
            "invalid_input",
        ),
        (
            vec!["hello", "--model", "s2.1-pro-free", "--latency", "low"],
            "",
            "invalid_input",
        ),
        (
            vec!["hello", "--model", "s3-pro-free", "--speed", "1.1"],
            "",
            "invalid_input",
        ),
        (
            vec![
                "hello",
                "--model",
                "s2.1-pro-free",
                "--volume",
                "-2",
                "--websocket",
            ],
            "",
            "invalid_input",
        ),
        (
            vec!["hello", "--model", "s3-pro-free", "--volume", "1", "--live"],
            "",
            "invalid_input",
        ),
        (
            vec![
                "hello",
                "--model",
                "s2.1-pro-free",
                "--volume",
                "0",
                "--speed",
                "1",
            ],
            "",
            "api_key_required",
        ),
        (
            vec!["hello", "--model", "s3-pro-free", "--volume", "0.0000001"],
            "",
            "api_key_required",
        ),
        (
            vec![
                "hello", "--model", "s3-pro", "--volume", "-3", "--speed", "1.1",
            ],
            "",
            "api_key_required",
        ),
        (vec!["hello", "-o", "-"], "", "output_conflict"),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_fishaudio"));
        cmd.current_dir(dir.path())
            .arg("tts")
            .args(&args)
            .args(["--use-api-key", "--json"]);
        if !args.contains(&"-o") {
            cmd.args(["-o", "out.mp3"]);
        }
        let mut child = cmd
            .env_remove("FISH_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !input.is_empty() {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        let result = child.wait_with_output().unwrap();
        assert!(result.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
            expected
        );
    }
    for args in [
        vec!["text", "--file", "script.txt"],
        vec!["--stdin", "--file", "script.txt"],
        vec!["text", "--stdin"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .arg("tts")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    assert!(!dir.path().join("out.mp3").exists());
}

#[test]
fn tts_help_exposes_defaults_and_rejects_unknown_models_before_synthesis() {
    let bin = env!("CARGO_BIN_EXE_fishaudio");
    let help = Command::new(bin).args(["tts", "--help"]).output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--live --stdin") && help.contains("timing.segments"));
    assert!(help.contains("[default: s3-pro]") && help.contains("[default: balanced]"));
    let invalid = Command::new(bin)
        .args(["tts", "hello", "--model", "misspelled-model"])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("misspelled-model")
    );
}

#[test]
fn top_up_checks_amounts_and_accepts_status_without_amount() {
    let home = tempfile::tempdir().unwrap();
    let check = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .args(["billing", "top-up"])
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        vec![],
        vec!["--amount", "0.99"],
        vec!["--amount", "1.001"],
        vec!["--amount", "10000.01"],
        vec!["status", "invalid/path"],
    ] {
        assert_eq!(check(&args).status.code(), Some(2));
    }
    for args in [
        vec!["--amount", "1.00", "--no-wait"],
        vec!["status", "cs_test", "--wait"],
    ] {
        let out = check(&args);
        assert_eq!(
            out.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn invalid_voice_arguments_fail_before_lookup() {
    for args in [
        vec!["list", "--page", "0"],
        vec!["list", "--page-size", "0"],
        vec!["list", "--page-size", "101"],
        vec!["list", "--query", " "],
        vec!["list", "--language", ""],
        vec!["get", "../wallet"],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .arg("voice")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
            "invalid_input"
        );
    }
}

#[test]
fn workspace_validation_precedes_credentials_and_network() {
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("existing.wav");
    std::fs::write(&output, b"keep").unwrap();
    let id = "abcdef0123456789abcdef0123456789";
    for args in [
        vec!["update", id],
        vec!["update", id, "--title", " "],
        vec!["create", "--title", "Test", "--audio", "missing.wav"],
        vec![
            "create", "--title", "Test", "--audio", "one", "--text", "a", "--text", "b",
        ],
        vec!["list", "--use-api-key"],
        vec!["list", "--mine", "--workspace", "../bad"],
        vec!["design", ""],
        vec!["design", "Warm voice", "-o", output.to_str().unwrap()],
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .arg("voice")
            .args(args)
            .arg("--json")
            .env_remove("FISH_API_KEY")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2));
        assert_eq!(
            serde_json::from_slice::<Value>(&result.stderr).unwrap()["error"]["code"],
            "invalid_input"
        );
        assert!(result.stdout.is_empty());
    }
    assert_eq!(std::fs::read(output).unwrap(), b"keep");
}

#[test]
#[cfg(unix)]
fn read_only_session_rejects_write_commands_even_with_a_key_in_the_environment() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join(".fishaudio");
    fs::create_dir(&session).unwrap();
    fs::set_permissions(&session, fs::Permissions::from_mode(0o700)).unwrap();
    let file = session.join("auth.json");
    fs::write(&file,br#"{"scope":"cli:read","device":{"mode":"issued","expires_at":4102444800,"team_id":"fixture-team","key_id":"fixture-id","api_key":"fixture-device","revocation_token":"fixture-revoke","scopes":["models:read"]},"access_token":"fixture","refresh_token":"fixture","expires_at":4102444800}"#).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tone.mp3");
    let input = fixture.to_str().unwrap();
    for args in [
        vec!["asr", input],
        vec!["dictionary", "create", "--name", "Read-only fixture"],
        vec![
            "audio",
            "infill",
            "--prefix",
            input,
            "--transcript",
            "hello",
            "-o",
            "out.wav",
        ],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env("FISH_API_KEY", "fixture")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stderr).unwrap()["error"]["code"],
            "scope_required"
        );
        assert!(output.stdout.is_empty());
        assert!(!dir.path().join("out.wav").exists());
    }
}

#[test]
fn batch_asr_catalog_matches_the_default_and_retired_alias() {
    let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
        .args(["api", "show", "POST", "/v1/asr", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let op: Value = serde_json::from_slice(&result.stdout).unwrap();
    let model = op["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "model" && p["in"] == "header")
        .unwrap();
    assert_eq!(model["schema"]["default"], "transcribe-2-pro");
    assert!(
        model["schema"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "transcribe-1")
    );
}

#[test]
fn live_asr_validates_its_source_model_and_output_before_auth() {
    let cli = env!("CARGO_BIN_EXE_fishaudio");
    let help = Command::new(cli).args(["asr", "--help"]).output().unwrap();
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--mic --language zh")
    );
    let audio = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tone.mp3");
    for (args, code) in [
        (vec!["--live", audio, "--model", "transcribe-1"], 2),
        (vec![audio, "--model", "transcribe-stream-2"], 2),
        (vec!["--mic", audio], 2),
        (vec!["--live"], 2),
        (vec!["--live", "missing.wav", "--jsonl"], 2),
        (vec!["--jsonl", audio], 2),
        (vec!["--live", audio, "--jsonl", "--json"], 2),
        (vec!["--live", audio, "--jsonl"], 3),
    ] {
        let out = Command::new(cli)
            .arg("asr")
            .args(&args)
            .arg("--use-api-key")
            .env_remove("FISH_API_KEY")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code), "{args:?}");
        assert!(out.stdout.is_empty());
        if code == 3 {
            let e: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
            assert_eq!(e["error"]["code"], "api_key_required");
        }
    }
}

#[test]
fn offline_help_connects_protocols_and_nested_agent_request_types() {
    let invoke = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(args)
            .output()
            .unwrap()
    };
    let protocols: Vec<Value> =
        serde_json::from_slice(&invoke(&["api", "protocols", "--json"]).stdout).unwrap();
    assert_eq!(protocols.len(), 4);
    for op in protocols {
        let path = op["path"].as_str().unwrap();
        let detail = invoke(&["api", "show", "ws", path, "--json"]);
        assert_eq!(serde_json::from_slice::<Value>(&detail.stdout).unwrap(), op);
    }
    let detail = invoke(&[
        "api",
        "show",
        "POST",
        "/v1/agent/agents",
        "--schema",
        "--json",
    ]);
    let operation: Value = serde_json::from_slice(&detail.stdout).unwrap();
    assert!(operation["response_schema"]["content"]["403"]["description"].is_string());
    let schema = &operation["request_schema"];
    let name = schema["content"]["application/json"]["$ref"]
        .as_str()
        .unwrap()
        .strip_prefix("#/components/schemas/")
        .unwrap();
    assert!(schema["components"]["schemas"][name]["properties"].is_object());
    let fallback =
        &schema["components"]["schemas"]["PublicAgentVoicePatch"]["properties"]["live3_fallback"];
    assert_eq!(
        fallback["anyOf"][0]["enum"],
        serde_json::json!(["fish_tts", "none"])
    );
    let config = invoke(&[
        "api",
        "show",
        "GET",
        "/v1/agent/agents/{agent_id}/config",
        "--schema",
        "--json",
    ]);
    let op: Value = serde_json::from_slice(&config.stdout).unwrap();
    let fallback = &op["response_schema"]["components"]["schemas"]["PublicAgentVoiceConfig"]["properties"]
        ["live3_fallback"];
    assert_eq!(fallback["default"], "fish_tts");
    for args in [
        vec!["tts", "--format", "bad", "--json"],
        vec!["duplex", "converse", "--jsonl", "--unknown"],
    ] {
        let bad = invoke(&args);
        assert_eq!(bad.status.code(), Some(2));
        assert!(bad.stdout.is_empty());
        let err: Value = serde_json::from_slice(&bad.stderr).unwrap();
        assert_eq!(err["error"]["code"], "invalid_input");
    }
}

#[test]
fn voice_and_phone_inputs_fail_before_sending_a_request() {
    let cases: &[(&[&str], &str)] = &[
        (
            &[
                "voice", "create", "--title", "Voice", "--audio", "one.wav", "--audio", "two.wav",
                "--text", "one",
            ],
            "one nonempty transcript",
        ),
        (
            &["voice", "update", "0123456789abcdef0123456789abcdef"],
            "at least one",
        ),
        (
            &["voice", "delete", "0123456789abcdef0123456789abcdef"],
            "--yes",
        ),
        (
            &["agent", "phone", "buy", "--number", "+12025550123"],
            "--yes",
        ),
        (
            &[
                "agent",
                "call",
                "start",
                "--agent",
                "demo",
                "--from-number-id",
                "line",
                "--to",
                "invalid",
                "--yes",
            ],
            "E.164",
        ),
        (&["agent", "phone", "release", "demo"], "--yes"),
        (&["agent", "call", "end", "demo"], "--yes"),
    ];
    for (args, message) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(*args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message),
            "{args:?}: {error}"
        );
    }
}

#[test]
fn non_tty_login_fails_fast_and_config_dir_isolates_session() {
    use std::process::Stdio;
    let temp = tempfile::tempdir().unwrap();
    let config_dir = temp.path().join("fishaudio-cfg");
    let bin = env!("CARGO_BIN_EXE_fishaudio");

    // Non-TTY auth login returns interactive_login_required (exit 3) without waiting
    let login = Command::new(bin)
        .args(["auth", "login", "--json"])
        .env("FISHAUDIO_CONFIG_DIR", &config_dir)
        .env_remove("FISH_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(login.status.code(), Some(3));
    let err: Value = serde_json::from_slice(&login.stderr).unwrap();
    assert_eq!(err["error"]["code"], "interactive_login_required");

    // Empty FISHAUDIO_CONFIG_DIR without FISH_API_KEY returns login_required (even if real HOME has auth.json)
    let status = Command::new(bin)
        .args(["auth", "status", "--json"])
        .env("FISHAUDIO_CONFIG_DIR", &config_dir)
        .env_remove("FISH_API_KEY")
        .output()
        .unwrap();
    assert_eq!(
        status.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let err: Value = serde_json::from_slice(&status.stderr).unwrap();
    assert_eq!(err["error"]["code"], "login_required");
    assert!(
        err["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FISH_API_KEY")
    );
}

#[cfg(unix)]
#[test]
fn update_check_self_replace_redirect_and_checksum_rejection() {
    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;
    use tiny_http::{Header, Response, Server};

    let temp = tempfile::tempdir().unwrap();
    let bin_dir = temp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let fishaudio_copy = bin_dir.join("fishaudio");
    let fa_link = bin_dir.join("fa");
    std::fs::copy(env!("CARGO_BIN_EXE_fishaudio"), &fishaudio_copy).unwrap();
    symlink("fishaudio", &fa_link).unwrap();

    // Build a valid archive containing an executable fixture that answers --version with 99.0.0.
    let fake_bin = b"#!/bin/sh\necho 'fishaudio 99.0.0'\n";
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut builder = tar::Builder::new(&mut gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(fake_bin.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "fishaudio", &fake_bin[..])
            .unwrap();
        builder.finish().unwrap();
    }
    let archive_bytes = gz.finish().unwrap();
    let digest_hex = {
        let d = Sha256::digest(&archive_bytes);
        d.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };

    // Determine compile-time target by asking the binary itself via update --check.
    let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
    let addr = server.server_addr().to_ip().unwrap();
    let base_url = format!("http://{addr}");

    let shutdown = Arc::new(AtomicBool::new(false));
    let tamper_checksum = Arc::new(AtomicBool::new(false));
    let serve_404 = Arc::new(AtomicBool::new(false));

    let srv = Arc::clone(&server);
    let stop = Arc::clone(&shutdown);
    let tamper = Arc::clone(&tamper_checksum);
    let not_found = Arc::clone(&serve_404);
    let archive_clone = archive_bytes.clone();
    let digest_clone = digest_hex.clone();
    let base_clone = base_url.clone();

    let handle = thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok(Some(req)) = srv.recv_timeout(std::time::Duration::from_millis(50)) else {
                continue;
            };
            let url = req.url().to_string();
            if not_found.load(Ordering::Relaxed) {
                let _ = req.respond(Response::from_string("not found").with_status_code(404));
                continue;
            }
            if url == "/latest.json" {
                let _ = req.respond(Response::from_string(
                    r#"{"version":"99.0.0","tag":"v99.0.0"}"#,
                ));
            } else if url == "/download/v99.0.0/SHA256SUMS" {
                let sum = if tamper.load(Ordering::Relaxed) {
                    "0".repeat(64)
                } else {
                    digest_clone.clone()
                };
                // Cover all supported Unix targets so this test passes on macOS/Linux arm64/x86_64.
                let body = [
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin",
                    "x86_64-unknown-linux-gnu",
                    "aarch64-unknown-linux-gnu",
                ]
                .into_iter()
                .map(|t| format!("{sum}  fishaudio-v99.0.0-{t}.tar.gz\n"))
                .collect::<String>();
                let _ = req.respond(Response::from_string(body));
            } else if url.starts_with("/download/v99.0.0/fishaudio-v99.0.0-")
                && url.ends_with(".tar.gz")
            {
                // Simulate GitHub Release 302 redirect to CDN asset path.
                let loc = Header::from_bytes(
                    &b"Location"[..],
                    format!("{base_clone}/cdn/archive.tar.gz").as_bytes(),
                )
                .unwrap();
                let _ = req.respond(
                    Response::from_string("")
                        .with_status_code(302)
                        .with_header(loc),
                );
            } else if url == "/cdn/archive.tar.gz" {
                let _ = req.respond(Response::from_data(archive_clone.clone()));
            } else {
                let _ = req.respond(Response::from_string("not found").with_status_code(404));
            }
        }
    });

    // 1. Check for updates (--check --json)
    let check = Command::new(&fa_link)
        .args(["update", "--check", "--json", "--base-url", &base_url])
        .output()
        .unwrap();
    assert_eq!(
        check.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let check_json: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(check_json["update_available"], true);
    assert_eq!(check_json["latest_version"], "99.0.0");

    // 2. Downgrade without --force fails with exit 2
    let downgrade = Command::new(&fa_link)
        .args([
            "update",
            "--version",
            "0.0.1",
            "--json",
            "--base-url",
            &base_url,
        ])
        .output()
        .unwrap();
    assert_eq!(downgrade.status.code(), Some(2));
    let err_json: Value = serde_json::from_slice(&downgrade.stderr).unwrap();
    assert_eq!(err_json["error"]["code"], "invalid_input");

    // 3. 404 returns release_unavailable
    serve_404.store(true, Ordering::Relaxed);
    let missing = Command::new(&fa_link)
        .args(["update", "--check", "--json", "--base-url", &base_url])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    let missing_json: Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert_eq!(missing_json["error"]["code"], "release_unavailable");
    assert_eq!(missing_json["error"]["http_status"], 404);
    serve_404.store(false, Ordering::Relaxed);

    // 4. Tampered SHA256SUMS aborts with checksum_mismatch and leaves binary untouched
    tamper_checksum.store(true, Ordering::Relaxed);
    let bad = Command::new(&fa_link)
        .args(["update", "--json", "--base-url", &base_url])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    let bad_json: Value = serde_json::from_slice(&bad.stderr).unwrap();
    assert_eq!(bad_json["error"]["code"], "checksum_mismatch");
    tamper_checksum.store(false, Ordering::Relaxed);

    // 5. Real self-update via `fa` symlink follows 302 redirect, verifies SHA-256, smoke-checks, and replaces `fishaudio`
    let upgraded = Command::new(&fa_link)
        .args(["update", "--yes", "--json", "--base-url", &base_url])
        .output()
        .unwrap();
    assert_eq!(
        upgraded.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&upgraded.stderr)
    );
    let up_json: Value = serde_json::from_slice(&upgraded.stdout).unwrap();
    assert_eq!(up_json["status"], "updated");
    assert_eq!(up_json["version"], "99.0.0");
    assert_eq!(up_json["sha256"], digest_hex);

    // Verify `fa` symlink still resolves to `fishaudio` and now runs the upgraded 99.0.0 executable
    assert_eq!(
        std::fs::read_link(&fa_link).unwrap(),
        std::path::Path::new("fishaudio")
    );
    let ver = Command::new(&fa_link).arg("--version").output().unwrap();
    assert_eq!(ver.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&ver.stdout).trim(),
        "fishaudio 99.0.0"
    );

    shutdown.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn offline_licenses_and_agent_contracts() {
    let invoke = |args: &[&str]| -> Value {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(result.status.success(), "{args:?}");
        serde_json::from_slice(&result.stdout).unwrap()
    };
    let licenses = invoke(&["licenses"]);
    assert!(
        licenses["license"]
            .as_str()
            .unwrap()
            .contains("Apache License")
    );
    assert_eq!(
        licenses["third_party"],
        include_str!("../THIRD_PARTY_NOTICES.txt")
    );
    let catalog = invoke(&["api", "list"]);
    assert_eq!(catalog.as_array().unwrap().len(), 145);
    for (method, path, command, raw) in [
        (
            "POST",
            "/v1/agent/sessions/delete",
            "fa agent sessions delete",
            false,
        ),
        ("GET", "/v1/asr/realtime", "fa asr --live", false),
        ("GET", "/v1/billing/usage", "fa billing usage", true),
    ] {
        let op = invoke(&["api", "show", method, path, "--schema"]);
        assert_eq!(op["cli"]["command"], command);
        assert_eq!(op["cli"]["api_call"], raw);
        assert!(op["response_schema"]["content"].is_object());
    }
    let config = invoke(&[
        "api",
        "show",
        "PATCH",
        "/v1/agent/agents/{agent_id}/config",
        "--schema",
    ]);
    let create = invoke(&["api", "show", "POST", "/v1/agent/agents", "--schema"]);
    for op in [&create, &config] {
        let custom = &op["request_schema"]["components"]["schemas"]["PublicAgentLLMCustomConfig"];
        assert_eq!(
            custom["properties"]["send_session_context"],
            serde_json::json!({
                "anyOf": [{"type":"boolean"},{"type":"null"}], "default": null
            })
        );
    }
    let read = invoke(&[
        "api",
        "show",
        "GET",
        "/v1/agent/agents/{agent_id}/config",
        "--schema",
    ]);
    for op in [&read, &config] {
        let custom =
            &op["response_schema"]["components"]["schemas"]["AgentLLMCustomConfigRedacted"];
        assert_eq!(
            custom["properties"]["send_session_context"],
            serde_json::json!({"type":"boolean","default":false})
        );
    }
    let schema = config["request_schema"].to_string();
    assert!(schema.contains("realtime") && schema.contains("pipeline"));
    assert!(config["response_schema"]["content"].get("503").is_none());
    let session = invoke(&["api", "show", "POST", "/v1/agent/sessions", "--schema"]);
    for path in [
        "/v1/agent/sessions",
        "/v1/agent/agents/{agent_id}/publish",
        "/v1/agent/agents/{agent_id}/versions/{version_number}/rollback",
        "/v1/agent/phone-calls",
    ] {
        let op = invoke(&["api", "show", "POST", path, "--schema"]);
        assert!(
            op["responses"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("422"))
        );
        let schema = &op["response_schema"];
        assert!(
            schema["content"]["422"]
                .to_string()
                .contains("Live3SetupUnsupportedMessage")
        );
        assert!(schema["components"]["schemas"]["Live3SetupMismatchEntity"].is_object());
    }
    let detail = invoke(&[
        "api",
        "show",
        "GET",
        "/v1/agent/sessions/{session_id}",
        "--schema",
    ]);
    assert!(
        detail["response_schema"]["content"]["200"]
            .to_string()
            .contains("engine_refusal")
    );
    assert!(
        detail["response_schema"]["components"]["schemas"]["AgentSessionEngineRefusal"].is_object()
    );
    for (op, name) in [
        (&config, "PublicAgentLLMCustomConfig"),
        (&session, "AgentLLMCustomPayload"),
    ] {
        let field = &op["request_schema"]["components"]["schemas"][name]["properties"]["response_timeout_ms"];
        assert_eq!(
            field["anyOf"],
            serde_json::json!([
                {"type": "integer", "minimum": 1000, "maximum": 60000},
                {"type": "null"}
            ])
        );
    }
    let response =
        &config["response_schema"]["components"]["schemas"]["AgentLLMCustomConfigRedacted"];
    assert_eq!(
        response["properties"]["response_timeout_ms"]["anyOf"],
        serde_json::json!([{"type": "integer"}, {"type": "null"}])
    );
}

#[test]
fn agent_confirmation_required_before_credentials_or_stdin() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &str)] = &[
        (&["publish", "demo"], "--yes"),
        (
            &["publish", "demo", "--summary", "--body", "missing.json"],
            "--yes",
        ),
        (
            &["publish", "demo", "--body", "-", "--use-api-key"],
            "--yes",
        ),
        (
            &[
                "call",
                "start",
                "--agent",
                "demo",
                "--from-number-id",
                "line",
                "--to",
                "+12025550123",
            ],
            "--yes",
        ),
        (&["create-phone-call", "--body", "-"], "--yes"),
        (
            &[
                "create-phone-call",
                "--body",
                "missing.json",
                "--idempotency-key",
                "same",
            ],
            "--yes",
        ),
        (&["delete", "demo"], "--confirm-name"),
        (&["sessions", "delete", "a", "b"], "--yes"),
        (&["delete-agent-sessions", "--body", "-"], "--yes"),
    ];
    for (args, flag) in cases {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .env_remove("FISH_API_KEY")
            .env("FISHAUDIO_CONFIG_DIR", dir.path())
            .args(["--json", "agent"])
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A piped affirmative answer must not substitute for a flag.
        let _ = child.stdin.take().unwrap().write_all(b"yes\n");
        let result = child.wait_with_output().unwrap();
        assert!(result.stdout.is_empty());
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        let err: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(err["error"]["code"], "confirmation_required", "{args:?}");
        assert_eq!(err["error"]["retryable"], false);
        assert!(err["error"]["message"].as_str().unwrap().contains(flag));
    }
}

#[test]
fn agent_confirmation_cannot_be_bypassed_by_generic_flags_or_api_call() {
    let dir = tempfile::tempdir().unwrap();
    for (args, code) in [
        (vec!["agent", "delete", "demo", "--yes"], "invalid_input"),
        (
            vec!["agent", "sessions", "delete", "a", "--yes", "--dry-run"],
            "invalid_input",
        ),
        (
            vec!["agent", "sessions", "delete", "a", "--body", "-", "--yes"],
            "invalid_input",
        ),
        (
            vec!["api", "call", "POST", "/v1/agent/sessions/delete", "--yes"],
            "dedicated_command",
        ),
        (
            vec!["api", "call", "GET", "/v1/asr/realtime"],
            "dedicated_command",
        ),
        (
            vec!["voice", "list", "--source", "invalid"],
            "invalid_input",
        ),
        (
            vec!["agent", "publish", "demo", "--yes=false"],
            "invalid_input",
        ),
        (
            vec!["api", "call", "POST", "/v1/agent/phone-calls", "--yes"],
            "dedicated_command",
        ),
        (
            vec![
                "api",
                "call",
                "POST",
                "/v1/agent/agents/{agent_id}/publish",
                "--yes",
            ],
            "dedicated_command",
        ),
        (
            vec![
                "api",
                "call",
                "DELETE",
                "/v1/agent/agents/{agent_id}",
                "--yes",
            ],
            "dedicated_command",
        ),
    ] {
        let result = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .env_remove("FISH_API_KEY")
            .env("FISHAUDIO_CONFIG_DIR", dir.path())
            .args(&args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(result.stdout.is_empty());
        assert_eq!(result.status.code(), Some(2));
        let err: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(err["error"]["code"], code, "{args:?}");
    }
}

#[test]
fn offline_audio_commands_fail_before_playback_without_an_interactive_terminal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.wav"), b"not audio").unwrap();
    for (args, code) in [
        (
            vec!["play", "a.wav", "--compare", "b.wav"],
            "interactive_required",
        ),
        (
            vec!["doctor", "audio", "broken.wav", "--play"],
            "decode_failed",
        ),
        (vec!["doctor", "audio", "missing.wav"], "invalid_input"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .current_dir(dir.path())
            .env_remove("FISH_API_KEY")
            .env("FISHAUDIO_CONFIG_DIR", dir.path().join("config"))
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let error: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["error"]["code"], code);
    }
    assert!(!dir.path().join("config").exists());
}

fn offline_cli(args: &[&str]) -> std::process::Output {
    let home = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_fishaudio"))
        .env_remove("FISH_API_KEY")
        .env("FISHAUDIO_CONFIG_DIR", home.path())
        .env("FISHAUDIO_UPDATE_CHECK", "0")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn command_help_explains_filters_sources_and_costs() {
    for (path, hints) in [
        ("voice update", &["--clear-tags", "omit"][..]),
        (
            "asr",
            &[
                "--verbatim",
                "--diarization-mode",
                "standard",
                "pro",
                "$0.06",
            ],
        ),
        ("voice list", &["--author-id", "--mine"]),
        (
            "agent create-knowledge-source",
            &["--source", "--url", "--refresh-frequency"],
        ),
        ("agent update-knowledge-source", &["--refresh-frequency"]),
        ("agent phone buy", &["full month", "not refund", "--yes"]),
        (
            "agent purchase-or-import-phone-number",
            &["full month", "not refund", "SIP", "--yes"],
        ),
        ("agent phone import", &["no monthly rental fee"]),
        ("agent phone release", &["not refunded", "--yes"]),
        ("agent release-phone-number", &["not refunded", "--yes"]),
        ("agent create", &["Realtime mode", "pipeline"]),
        ("agent update-draft-config", &["Realtime mode", "pipeline"]),
    ] {
        let mut args: Vec<_> = path.split_whitespace().collect();
        args.push("--help");
        let out = offline_cli(&args);
        assert!(out.status.success(), "{path}");
        let help = String::from_utf8(out.stdout).unwrap();
        for hint in hints {
            assert!(help.contains(hint), "{path}: missing {hint}");
        }
    }
}

#[test]
fn invalid_inputs_and_unconfirmed_orders_stop_before_authentication() {
    for (args, expected) in [
        (
            "voice update 0123456789abcdef0123456789abcdef --clear-tags --tag calm",
            2,
        ),
        ("voice list --mine --author-id author1", 2),
        ("voice list --mine --source pvc", 2),
        ("voice list --mine --licensed", 2),
        ("voice list --mine --sort-by score", 2),
        ("voice list --visibility private", 2),
        ("voice list --mine --visibility unknown", 2),
        (
            "asr --live tests/fixtures/tone.mp3 --diarization-mode pro --use-api-key",
            2,
        ),
        (
            "asr --live tests/fixtures/tone.mp3 --diarize false --diarization-mode pro --use-api-key",
            2,
        ),
        (
            "asr --live tests/fixtures/tone.mp3 --model transcribe-stream-1 --verbatim false --use-api-key",
            2,
        ),
        (
            "asr --live tests/fixtures/tone.mp3 --model transcribe-stream-1 --diarize true --diarization-mode standard --use-api-key",
            2,
        ),
        (
            "asr tests/fixtures/tone.mp3 --diarization-mode pro --use-api-key",
            2,
        ),
        (
            "asr --live tests/fixtures/tone.mp3 --verbatim true --use-api-key",
            3,
        ),
        (
            "asr --live tests/fixtures/tone.mp3 --verbatim false --diarize true --diarization-mode pro --use-api-key",
            3,
        ),
        ("agent create-knowledge-source", 2),
        (
            "agent create-knowledge-source --url https://example.org --source guide.md",
            2,
        ),
        (
            "agent create-knowledge-source --source guide.md --refresh-frequency daily",
            2,
        ),
        ("agent update-knowledge-source ks_1", 2),
        ("asr", 2),
        ("tts", 2),
        ("tts --timestamps", 2),
        ("audio infill", 2),
        ("voice design", 2),
    ] {
        let argv: Vec<_> = args.split_whitespace().chain(["--json"]).collect();
        let out = offline_cli(&argv);
        assert_eq!(out.status.code(), Some(expected), "{args}");
        assert!(out.stdout.is_empty(), "{args}");
        assert!(serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"].is_string());
    }
    for args in [
        "agent purchase-or-import-phone-number --body missing.json --json",
        "agent purchase-or-import-phone-number --body - --json",
        "agent release-phone-number pn_1 --json",
    ] {
        let out = offline_cli(&args.split_whitespace().collect::<Vec<_>>());
        assert_eq!(out.status.code(), Some(2), "{args}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"],
            "confirmation_required"
        );
    }
}

#[test]
fn catalog_includes_knowledge_refresh_audit_actors_timezones_and_required_bodies() {
    let show = |method: &str, path: &str| -> Value {
        let out = offline_cli(&["api", "show", method, path, "--schema", "--json"]);
        assert!(out.status.success(), "{method} {path}");
        serde_json::from_slice(&out.stdout).unwrap()
    };
    for path in [
        "/v1/asr",
        "/v1/tts",
        "/v1/tts/stream/with-timestamp",
        "/v1/audio/infill",
        "/v1/voice-design",
    ] {
        assert_eq!(show("POST", path)["body_required"], true, "{path}");
    }
    let ks = show("POST", "/v1/agent/knowledge-sources");
    let web = &ks["request_schema"]["content"]["multipart/form-data"]["properties"];
    assert!(web.get("url").is_some() && web.get("refresh_frequency").is_some());
    let responses = &ks["response_schema"]["content"];
    assert!(responses.get("409").is_some() && responses.get("429").is_some());
    assert!(
        responses["201"]["content"]["application/json"]["properties"]
            .get("source_url")
            .is_some()
    );
    let fields = |path: &str, name: &str| {
        show("GET", path)["response_schema"]["components"]["schemas"][name]["properties"].clone()
    };
    let snapshot = fields(
        "/v1/agent/agents/{agent_id}/config",
        "PublicAgentKnowledgeSourceSnapshot",
    );
    assert!(snapshot.get("follows_latest").is_some());
    let actor = fields("/v1/audit-logs", "AuditLogV1Actor");
    assert!(
        actor["type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t == "service_account")
    );
    let next = fields("/v1/agent/campaigns", "CampaignNextCall");
    assert!(next.get("reason").is_some() && next.get("timezone").is_some());
    let contact = fields(
        "/v1/agent/campaigns/{campaign_id}/contacts",
        "CampaignContactEntity",
    );
    assert!(contact.get("resolved_timezone").is_some());
    assert!(contact.get("outcome").is_some());
    let report_path = "/v1/agent/campaigns/{campaign_id}/report";
    let report = show("GET", report_path);
    assert_eq!(report["cli"]["command"], "fa agent campaign report");
    assert_eq!(report["cli"]["api_key_permission"], "agents:read");
    let quote = fields(report_path, "CampaignOutcomesOutdated");
    assert_eq!(quote["calls"]["type"], "integer");
    for field in ["amount_usd", "rate_usd"] {
        assert_eq!(quote[field]["type"], "string");
    }
    let paid = offline_cli(&[
        "api",
        "show",
        "POST",
        "/v1/agent/campaigns/{campaign_id}/outcomes/rejudge",
        "--json",
    ]);
    assert!(!paid.status.success());
}

#[test]
fn engine_and_voice_commands_are_unambiguous_offline() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fishaudio"))
            .args(args)
            .arg("--json")
            .env_remove("FISH_API_KEY")
            .output()
            .unwrap()
    };
    let id = "0123456789abcdef0123456789abcdef";
    let get = run(&["models", "get", "transcribe-stream-2"]);
    let via_asr = run(&["asr", "models", "transcribe-stream-2"]);
    assert!(get.status.success() && via_asr.status.success());
    assert_eq!(get.stdout, via_asr.stdout);
    let value: Value = serde_json::from_slice(&get.stdout).unwrap();
    assert_eq!(value["source"], "cli");
    assert_eq!(value["mode"], "live");
    assert_eq!(value["is_default"], true);
    assert!(value["metadata"].is_null());
    for (args, code, hint) in [
        (vec!["model", "create"], "unknown_command", "fa voice"),
        (
            vec!["--json", "model", "get", id],
            "unknown_command",
            "fa models",
        ),
        (vec!["models", "get", id], "invalid_input", "fa voice get"),
        (
            vec!["voice", "get", "s3-pro"],
            "invalid_input",
            "fa models get",
        ),
        (
            vec!["tts", "hello", "--voice", "s3-pro"],
            "invalid_input",
            "--model",
        ),
        (
            vec!["voice", "delete", id],
            "confirmation_required",
            "--yes",
        ),
        (
            vec!["voice", "wait", id, "--timeout", "0"],
            "invalid_input",
            "--timeout",
        ),
        (
            vec![
                "voice",
                "create",
                "--audio",
                "unused.wav",
                "--title",
                "Demo",
                "--timeout",
                "30",
            ],
            "invalid_input",
            "--wait",
        ),
        (
            vec![
                "voice",
                "update",
                id,
                "--workspace",
                "not-an-id",
                "--tag",
                "test",
            ],
            "invalid_input",
            "--workspace",
        ),
    ] {
        let result = run(&args);
        assert_eq!(result.status.code(), Some(2), "{args:?}");
        assert!(result.stdout.is_empty());
        let err: Value = serde_json::from_slice(&result.stderr).unwrap();
        assert_eq!(err["error"]["code"], code, "{args:?}");
        assert!(
            err["error"]["message"].as_str().unwrap().contains(hint),
            "{err}"
        );
    }
    for (method, path, name) in [
        ("GET", "/model", "list"),
        ("GET", "/model/{id}", "get"),
        ("POST", "/model", "create"),
        ("PATCH", "/model/{id}", "update"),
        ("DELETE", "/model/{id}", "delete"),
    ] {
        let out = run(&["api", "show", method, path]);
        assert!(out.status.success());
        let op: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(op["cli"]["command"], format!("fa voice {name}"));
    }
}
