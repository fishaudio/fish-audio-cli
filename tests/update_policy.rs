use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command, time::Duration};
use tiny_http::{Response, Server};

struct Install {
    root: tempfile::TempDir,
    exe: PathBuf,
    #[cfg(target_os = "linux")]
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Install {
    fn new() -> Self {
        // A concurrent fork can inherit the writer for another test's binary
        // until exec. Keep copy and launch together to avoid Linux ETXTBSY.
        #[cfg(target_os = "linux")]
        let _guard = {
            static INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());
            INSTALL.lock().unwrap_or_else(|err| err.into_inner())
        };
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let exe = bin.join(format!("fishaudio{}", std::env::consts::EXE_SUFFIX));
        fs::copy(env!("CARGO_BIN_EXE_fishaudio"), &exe).unwrap();
        Self {
            root,
            exe,
            #[cfg(target_os = "linux")]
            _guard,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.exe);
        command
            .current_dir(self.root.path())
            .env_remove("FISHAUDIO_UPDATE_CHECK")
            .env_remove("FISHAUDIO_RELEASE_BASE_URL")
            .env("FISHAUDIO_CONFIG_DIR", self.root.path().join("config"));
        command
    }

    fn mark(&self, name: &str) {
        let path = self.root.path().join("share/fishaudio");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(name), "").unwrap();
    }
}

fn run(command: &mut Command, args: &[&str], code: i32) -> Value {
    let out = command.args(args).arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(code), "{out:?}");
    if code == 0 {
        assert!(out.stderr.is_empty(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    } else {
        assert!(out.stdout.is_empty(), "{out:?}");
        serde_json::from_slice(&out.stderr).unwrap()
    }
}

#[test]
fn settings_are_user_scoped_and_environment_overrides_are_temporary() {
    let install = Install::new();
    let show = ["update", "policy"];
    fs::write(
        install.root.path().join("update-policy.json"),
        r#""notify""#,
    )
    .unwrap();
    let initial = run(&mut install.command(), &show, 0);
    assert_eq!(initial["effective"], "off");
    assert!(initial["configured"].is_null());
    assert!(!install.root.path().join("config").exists());

    fs::write(install.exe.with_file_name(".fishaudio-notify"), "").unwrap();
    assert_eq!(run(&mut install.command(), &show, 0)["source"], "installer");
    let saved = run(&mut install.command(), &["self-update", "policy", "off"], 0);
    assert_eq!(saved["effective"], "off");
    let override_mode = run(
        install.command().env("FISHAUDIO_UPDATE_CHECK", "1"),
        &show,
        0,
    );
    assert_eq!(override_mode["effective"], "notify");
    assert_eq!(override_mode["source"], "environment");
    assert_eq!(override_mode["configured"], "off");
    assert_eq!(run(&mut install.command(), &show, 0)["effective"], "off");

    let overridden = run(
        install.command().env("FISHAUDIO_UPDATE_CHECK", "0"),
        &["update", "policy", "notify"],
        0,
    );
    assert_eq!(overridden["configured"], "notify");
    assert_eq!(overridden["effective"], "off");
    let active = run(&mut install.command(), &show, 0);
    assert_eq!(active["effective"], "notify");
    assert_eq!(active["auto_install"], false);

    let dir = install.root.path().join("config");
    let entries = fs::read_dir(&dir).unwrap().count();
    assert_eq!(entries, 1, "no session or release check should be created");
    fs::write(dir.join("update-policy.json"), "broken").unwrap();
    assert_eq!(
        run(&mut install.command(), &show, 2)["error"]["code"],
        "invalid_update_policy"
    );
    run(&mut install.command(), &["update", "policy", "off"], 0);
}

#[test]
fn policy_cannot_trigger_install_or_combine_with_upgrade_options() {
    let install = Install::new();
    for args in [
        ["--json", "update", "policy"],
        ["update", "--json", "policy"],
        ["update", "policy", "--json"],
        ["self-update", "--json", "policy"],
    ] {
        let output = install.command().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let policy: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(policy["effective"], "off");
    }
    for args in [
        vec!["update", "policy", "auto"],
        vec!["update", "policy", "--check"],
        vec!["update", "--check", "policy"],
        vec!["update", "--force", "policy", "notify"],
        vec!["self-update", "--yes", "policy"],
        vec!["update", "--version", "9.9.9", "policy"],
        vec!["update", "--base-url", "http://127.0.0.1:1", "policy"],
    ] {
        assert_eq!(
            run(&mut install.command(), &args, 2)["error"]["code"],
            "invalid_input"
        );
    }
    assert!(!install.root.path().join("config").exists());
}

#[test]
fn package_checks_require_the_right_manager_architecture_and_stable_version() {
    let install = Install::new();
    let target = env!("FISHAUDIO_BUILD_TARGET");
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let handler = std::thread::spawn(move || {
        for (channel, targets, version) in [
            ("homebrew", vec![target], "9.9.9"),
            ("apt", vec![target], "9.9.9"),
            ("apt", vec!["other"], "9.9.9"),
            ("apt", vec![target], "9.9.9-rc"),
            ("homebrew", vec![target], "9.9.9"),
        ] {
            let request = server
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), "/latest.json");
            request
                .respond(Response::from_string(
                    json!({
                        "channel": channel, "version": version, "targets": targets
                    })
                    .to_string(),
                ))
                .unwrap();
        }
    });
    let check = ["update", "--check", "--base-url", &base];
    for (marker, command) in [("homebrew", "brew upgrade"), ("apt", "sudo apt")] {
        install.mark(marker);
        let status = run(&mut install.command(), &["update", "policy"], 0);
        assert_eq!(status["effective"], "off");
        assert_eq!(status["channel"], marker);
        assert!(
            status["upgrade_command"]
                .as_str()
                .unwrap()
                .starts_with(command)
        );
        let report = run(&mut install.command(), &check, 0);
        assert_eq!(report["channel"], marker);
        assert_eq!(report["update_available"], true);
        assert_eq!(
            run(&mut install.command(), &["update", "--force"], 2)["error"]["code"],
            "managed_installation"
        );
        if marker == "homebrew" {
            fs::remove_file(install.root.path().join("share/fishaudio/homebrew")).unwrap();
        }
    }
    for _ in 0..3 {
        assert_eq!(
            run(&mut install.command(), &check, 1)["error"]["code"],
            "release_unavailable"
        );
    }
    handler.join().unwrap();
}
