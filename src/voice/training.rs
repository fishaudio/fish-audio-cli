use super::{
    Voice,
    workspace::{Workspace, voice_url},
};
use crate::{Failure, Output, auth, failure, terminal};
use anyhow::{Result, ensure};
use clap::Args;
use reqwest::blocking::Client;
use serde_json::json;
use std::{
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(crate) struct Wait {
    #[arg(value_parser=crate::parse_id)]
    pub(super) id: String,
    /// Maximum seconds to wait for this voice
    #[arg(long, default_value_t=120, value_parser=clap::value_parser!(u64).range(1..=3600))]
    pub(super) timeout: u64,
    #[command(flatten)]
    pub(super) target: Workspace,
}

impl Wait {
    pub(super) fn execute(self, client: &Client, issuer: &str, json_mode: bool) -> Result<Output> {
        let key = self.target.key("models:read")?;
        self.run(client, issuer, &key, None, json_mode)
    }

    // A successful POST is never repeated, even when checking training fails.
    pub(super) fn run(
        &self,
        client: &Client,
        issuer: &str,
        key: &str,
        initial: Option<Voice>,
        json_mode: bool,
    ) -> Result<Output> {
        let created = initial.is_some();
        let _loading = terminal::loading("Waiting for voice training", json_mode);
        let voice = self.poll(client, issuer, key, initial).map_err(|mut err| {
            let resume = self.target.command(&format!("wait {}", self.id));
            if !err.is::<Failure>() {
                err = failure(
                    "training_status_unknown",
                    1,
                    "Could not verify the voice's training status.",
                );
            }
            if let Some(f) = err.downcast_mut::<Failure>() {
                f.6.voice_id = Some(self.id.clone());
                if created {
                    // A script must not retry the original create command.
                    if f.1 == 5 {
                        f.1 = 1;
                    }
                    f.2 = format!("Created voice {}. Do not create it again. {}", self.id, f.2);
                }
                if f.0 != "training_failed" {
                    f.2.push_str(&format!(" Check again with '{resume}'."));
                }
            }
            err
        })?;
        Ok(Output::new(json!(voice), voice.details()))
    }

    fn poll(
        &self,
        client: &Client,
        issuer: &str,
        key: &str,
        mut current: Option<Voice>,
    ) -> Result<Voice> {
        let url = voice_url(issuer, &self.id)?;
        let deadline = Instant::now() + Duration::from_secs(self.timeout);
        loop {
            if let Some(voice) = current.take() {
                ensure!(voice.id == self.id, "Unexpected voice ID");
                match voice.state.as_str() {
                    "trained" => return Ok(voice),
                    "failed" => {
                        return Err(failure(
                            "training_failed",
                            4,
                            &format!("Training failed for voice {}.", self.id),
                        ));
                    }
                    "training" | "created" => {}
                    _ => {
                        return Err(failure(
                            "training_status_unknown",
                            1,
                            "Unrecognized voice training status.",
                        ));
                    }
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(failure("wait_timeout", 5, "The voice is still training."));
            }
            let req = self.target.authorize(
                client.get(&url).timeout(left.min(Duration::from_secs(20))),
                key,
            );
            let next: Voice = auth::checked(req.send(), "Check voice training")?.json()?;
            if matches!(next.state.as_str(), "training" | "created") && next.id == self.id {
                thread::sleep(
                    Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            current = Some(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use tiny_http::{Response, Server};

    const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const WS: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn wait() -> Wait {
        Wait {
            id: ID.to_owned(),
            timeout: 4,
            target: Workspace {
                workspace: Some(WS.to_owned()),
                use_api_key: true,
            },
        }
    }

    fn voice(state: &str) -> Voice {
        serde_json::from_value(json!({
            "_id":ID, "type":"tts", "title":"Demo", "description":"", "state":state,
            "author":{"nickname":"test"},"tags":[],"languages":["en"]
        }))
        .unwrap()
    }

    #[test]
    fn training_checks_the_created_voice_in_the_selected_workspace() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let get = thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(req.method(), &tiny_http::Method::Get);
            assert_eq!(req.url(), format!("/oauth/cli/voices/{ID}"));
            for (name, expected) in [("Authorization", "Bearer test-key"), ("X-Workspace-Id", WS)] {
                assert!(
                    req.headers()
                        .iter()
                        .any(|h| h.field.equiv(name) && h.value.as_str() == expected)
                );
            }
            req.respond(Response::from_string(json!(voice("trained")).to_string()))
                .unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let output = wait()
            .run(&client, &issuer, "test-key", Some(voice("training")), true)
            .unwrap();
        get.join().unwrap();
        assert_eq!(output.data["id"], ID);
        assert_eq!(output.data["state"], "trained");
    }

    #[test]
    fn a_training_timeout_after_create_must_never_retry_the_write() {
        let client = Client::builder().no_proxy().build().unwrap();
        let mut check = wait();
        check.timeout = 0;
        let run = |initial| check.run(&client, "http://127.0.0.1:1", "test-key", initial, true);
        assert!(run(Some(voice("trained"))).is_ok());
        for (initial, code, retryable) in [
            (None, "wait_timeout", true),
            (Some(voice("created")), "wait_timeout", false),
            (Some(voice("failed")), "training_failed", false),
            (Some(voice("unexpected")), "training_status_unknown", false),
        ] {
            let err = run(initial).err().expect("waiting should fail");
            let (_, msg) = crate::format_failure(&err, true);
            let obj: Value = serde_json::from_str(&msg).unwrap();
            assert_eq!(obj["error"]["code"], code);
            assert_eq!(obj["error"]["voice_id"], ID);
            assert_eq!(obj["error"]["retryable"], retryable);
            if code != "training_failed" {
                assert!(msg.contains(&format!(
                    "fa voice wait {ID} --workspace {WS} --use-api-key"
                )));
            }
        }
    }
}
