use super::{Call, invalid};
use crate::{Output, auth, parse_id, terminal::one_line};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    thread,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(crate) struct Models {
    /// Use FISH_API_KEY instead of the signed-in device key
    #[arg(long, global = true)]
    use_api_key: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Create a reusable voice model from recordings (private by default)
    #[command(
        after_help = "Example: fa model create --title Narrator --audio voice.wav --text 'Sample transcript' --wait --json\nUse the returned id with fa tts --voice ID. Repeat --audio/--text for paired samples. Public publishing is available on the website."
    )]
    Create {
        #[arg(long)]
        title: String,
        #[arg(long = "audio", required = true)]
        voices: Vec<String>,
        #[arg(long = "text")]
        texts: Vec<String>,
        /// Original Voice Design signature for each WAV, in matching order
        #[arg(long = "signature")]
        signatures: Vec<String>,
        #[command(flatten)]
        metadata: Metadata,
        /// Wait for the new model to finish training
        #[arg(long)]
        wait: bool,
        /// Maximum time to poll after creation, in seconds
        #[arg(long, requires="wait",value_parser=clap::value_parser!(u64).range(1..=3600))]
        timeout: Option<u64>,
    },
    /// Inspect a voice model with team credentials (including private models)
    Get {
        #[arg(value_parser=parse_id)]
        id: String,
    },
    /// Wait for a previously created model to finish training
    Wait {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(long,default_value_t=120,value_parser=clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
    },
    /// Edit a voice model's metadata
    #[command(
        after_help = "Fields you omit keep their current values. Use --clear-tags alone or with other fields to remove all tags."
    )]
    Update {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(long)]
        title: Option<String>,
        /// Remove all tags
        #[arg(long, conflicts_with = "tag")]
        clear_tags: bool,
        #[command(flatten)]
        metadata: Metadata,
    },
    /// Permanently delete a voice model after confirming its ID
    Delete {
        #[arg(value_parser=parse_id)]
        id: String,
        /// Skip the interactive confirmation
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Args, Default)]
struct Metadata {
    #[arg(long)]
    description: Option<String>,
    /// Local cover image
    #[arg(long)]
    cover: Option<String>,
    /// Use unlist to allow access by link
    #[arg(long,value_parser=["private","unlist"])]
    visibility: Option<String>,
    /// Replace model tags (repeat to set several); omit to keep existing tags
    #[arg(long)]
    tag: Vec<String>,
}
impl Metadata {
    fn validate_tags(&self) -> Result<()> {
        if self.tag.iter().any(|t| t.trim().is_empty()) {
            return Err(invalid(
                "Each --tag must be nonempty. Use --clear-tags to remove all tags.",
            ));
        }
        Ok(())
    }
    fn apply(self, call: &mut Call) {
        for (name, value) in [
            ("description", self.description),
            ("visibility", self.visibility),
        ] {
            if let Some(value) = value {
                call.field.push(format!("{name}={value}"));
            }
        }
        call.field
            .extend(self.tag.into_iter().map(|tag| format!("tags={tag}")));
        if let Some(path) = self.cover {
            call.file.push(format!("cover_image={path}"));
        }
    }
}

fn build_update_call(
    id: &str,
    title: Option<String>,
    clear_tags: bool,
    metadata: Metadata,
    use_api_key: bool,
) -> Result<Call> {
    if title.is_none()
        && metadata.description.is_none()
        && metadata.cover.is_none()
        && metadata.visibility.is_none()
        && metadata.tag.is_empty()
        && !clear_tags
    {
        return Err(invalid("Specify at least one model field to update."));
    }
    if clear_tags && !metadata.tag.is_empty() {
        return Err(invalid("Cannot combine --clear-tags with --tag."));
    }
    if title.as_ref().is_some_and(|v| v.trim().is_empty()) {
        return Err(invalid("Use a nonempty model title."));
    }
    metadata.validate_tags()?;
    let mut call = Call::named("PATCH", "/model/{id}", use_api_key);
    call.param.push(format!("id={id}"));
    if metadata.cover.is_some() {
        if let Some(title) = title {
            call.field.push(format!("title={title}"));
        }
        metadata.apply(&mut call);
        if clear_tags {
            call.field.push("tags=".into());
        }
    } else {
        let mut body = serde_json::Map::new();
        if let Some(title) = title {
            body.insert("title".into(), json!(title));
        }
        if let Some(description) = metadata.description {
            body.insert("description".into(), json!(description));
        }
        if let Some(visibility) = metadata.visibility {
            body.insert("visibility".into(), json!(visibility));
        }
        if clear_tags {
            body.insert("tags".into(), json!([]));
        } else if !metadata.tag.is_empty() {
            body.insert("tags".into(), json!(metadata.tag));
        }
        call.json_body = Some(Value::Object(body));
    }
    Ok(call)
}
fn lookup(id: &str, use_key: bool, timeout: Duration) -> Result<Value> {
    let req = auth::http()?
        .get(format!("{}/model/{id}", auth::ISSUER))
        .timeout(timeout)
        .bearer_auth(auth::business_key(use_key, "models:read|tts:write")?);
    let data: Value = auth::checked(req.send(), "Voice model lookup")?.json()?;
    ensure!(
        data["_id"] == id || data["id"] == id,
        "Unexpected model in lookup response"
    );
    Ok(data)
}
fn receipt(id: &str, mut data: Value) -> Result<Output> {
    if !data.is_object() {
        data = json!({});
    }
    data["id"] = id.into();
    let human = format!(
        "{}  {}  {}",
        id,
        one_line(data["title"].as_str().unwrap_or("")),
        one_line(data["state"].as_str().unwrap_or(""))
    );
    Ok(Output::new(data, human.trim_end().into()))
}
fn wait_ready(id: &str, use_key: bool, timeout: u64, mut state: Value) -> Result<Output> {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        match state["state"].as_str() {
            Some("trained") => return receipt(id, state),
            Some("failed") => {
                return Err(crate::failure(
                    "training_failed",
                    4,
                    &format!("Model {id} training failed."),
                ));
            }
            _ => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(crate::failure(
                "wait_timeout",
                5,
                &format!("Model {id} is not ready. Resume with 'fa model wait {id}'."),
            ));
        }
        state = lookup(id, use_key, left.min(Duration::from_secs(20))).inspect_err(|_| {
            eprintln!("Resume with 'fa model wait {id}'.");
        })?;
        if !matches!(state["state"].as_str(), Some("trained" | "failed")) {
            thread::sleep(
                Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}
impl Models {
    pub(crate) fn execute(self) -> Result<Output> {
        let key = self.use_api_key;
        match self.action {
            Action::Create {
                title,
                voices,
                texts,
                signatures,
                metadata,
                wait,
                timeout,
            } => {
                if title.trim().is_empty()
                    || voices.len() > 20
                    || (!texts.is_empty() && texts.len() != voices.len())
                    || (!signatures.is_empty() && signatures.len() != voices.len())
                {
                    return Err(invalid(
                        "Use a nonempty title, 1–20 audio files, and one transcript or signature per file when supplied.",
                    ));
                }
                metadata.validate_tags()?;
                let mut call = Call::named("POST", "/model", key);
                call.field.extend([
                    "type=tts".into(),
                    "train_mode=fast".into(),
                    format!("title={title}"),
                ]);
                call.file
                    .extend(voices.into_iter().map(|v| format!("voices={v}")));
                call.field
                    .extend(texts.into_iter().map(|v| format!("texts={v}")));
                call.field.extend(
                    signatures
                        .into_iter()
                        .map(|v| format!("voice_design_signatures={v}")),
                );
                metadata.apply(&mut call);
                let data = call.dispatch()?.data;
                let id = data["_id"]
                    .as_str()
                    .or(data["id"].as_str())
                    .context("Missing created model ID. Check your models before retrying.")?
                    .to_owned();
                ensure!(crate::valid_id(&id), "Invalid created model ID");
                if wait {
                    wait_ready(&id, key, timeout.unwrap_or(120), data)
                } else {
                    receipt(&id, data)
                }
            }
            Action::Get { id } => receipt(&id, lookup(&id, key, Duration::from_secs(20))?),
            Action::Wait { id, timeout } => wait_ready(&id, key, timeout, Value::Null),
            Action::Update {
                id,
                title,
                clear_tags,
                metadata,
            } => {
                build_update_call(&id, title, clear_tags, metadata, key)?.dispatch()?;
                Ok(Output::new(
                    json!({"id":id,"updated":true}),
                    format!("Updated model {id}"),
                ))
            }
            Action::Delete { id, yes } => {
                if !yes && !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
                    return Err(invalid("Use --yes to confirm model deletion in scripts."));
                }
                let model = lookup(&id, key, Duration::from_secs(20))?;
                eprintln!(
                    "Delete model {:?} ({id})",
                    one_line(model["title"].as_str().unwrap_or(""))
                );
                if !yes {
                    eprint!("Type the model ID to permanently delete it: ");
                    io::stderr().flush()?;
                    let mut line = String::new();
                    io::stdin().read_line(&mut line)?;
                    if line.trim() != id {
                        return Err(invalid("Model ID does not match. Deletion cancelled."));
                    }
                }
                let mut call = Call::named("DELETE", "/model/{id}", key);
                call.param.push(format!("id={id}"));
                call.yes = true;
                call.dispatch()?;
                Ok(Output::new(
                    json!({"id":id,"deleted":true}),
                    format!("Deleted model {id}"),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use reqwest::blocking::Client;
    use std::fs;
    use tiny_http::{Response, Server};
    use url::Url;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn parse_update(args: &[&str]) -> Result<Call> {
        let cli = crate::Cli::try_parse_from(
            ["fa", "model", "update", ID, "--use-api-key"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let crate::Command::Model(Models {
            use_api_key,
            action:
                Action::Update {
                    id,
                    title,
                    clear_tags,
                    metadata,
                },
        }) = cli.command
        else {
            unreachable!()
        };
        build_update_call(&id, title, clear_tags, metadata, use_api_key)
    }

    fn send_single_patch(call: &Call) -> (String, Vec<u8>) {
        let ops: Vec<Value> =
            serde_json::from_str(include_str!("../../../data/operations.json")).unwrap();
        let op = crate::catalog::find(&ops, &call.method, &call.path).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = Url::parse(&format!("http://{}", server.server_addr())).unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        thread::scope(|scope| {
            let receiver = scope.spawn(|| {
                let mut req = server
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap()
                    .expect("expected single PATCH request");
                assert_eq!(req.method().as_str(), "PATCH");
                assert_eq!(req.url(), format!("/model/{ID}"));
                let content_type = req
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Content-Type"))
                    .map(|h| h.value.as_str().to_owned())
                    .unwrap_or_default();
                let mut body = Vec::new();
                req.as_reader().read_to_end(&mut body).unwrap();
                req.respond(Response::empty(204)).unwrap();
                (content_type, body)
            });
            call.call_at(op, &client, base, || Ok("fixture-key".into()))
                .unwrap();
            let received = receiver.join().unwrap();
            assert!(
                server.try_recv().unwrap().is_none(),
                "must not send a second request"
            );
            received
        })
    }

    #[test]
    fn clear_tags_alone_and_with_metadata_sends_single_patch() {
        let standalone = parse_update(&["--clear-tags"]).unwrap();
        let (ct, body) = send_single_patch(&standalone);
        assert!(ct.starts_with("application/json"), "{ct}");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"tags": []})
        );

        let combined = parse_update(&[
            "--title",
            "Narrator",
            "--description",
            "Warm voice",
            "--visibility",
            "unlist",
            "--clear-tags",
        ])
        .unwrap();
        let (ct, body) = send_single_patch(&combined);
        assert!(ct.starts_with("application/json"), "{ct}");
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({
                "title": "Narrator",
                "description": "Warm voice",
                "visibility": "unlist",
                "tags": []
            })
        );
    }

    #[test]
    fn clear_tags_with_cover_sends_empty_multipart_tags_in_single_patch() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let call = parse_update(&[
            "--title",
            "Narrator",
            "--description",
            "Updated",
            "--cover",
            path,
            "--clear-tags",
        ])
        .unwrap();
        let (ct, body) = send_single_patch(&call);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"title\"\r\n\r\nNarrator\r\n"));
        assert!(text.contains("name=\"description\"\r\n\r\nUpdated\r\n"));
        assert!(text.contains("name=\"cover_image\"") && text.contains("png-bytes"));
        assert!(text.contains("name=\"tags\"\r\n\r\n\r\n"), "{text}");
        assert_eq!(text.matches("name=\"tags\"").count(), 1);
    }

    #[test]
    fn omitted_tags_are_not_backfilled_and_keep_existing_tags() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let json_only = parse_update(&["--title", "Renamed"]).unwrap();
        let (ct, body) = send_single_patch(&json_only);
        assert!(ct.starts_with("application/json"), "{ct}");
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed, json!({"title": "Renamed"}));
        assert!(parsed.get("tags").is_none());

        let with_cover = parse_update(&["--description", "New", "--cover", path]).unwrap();
        let (ct, body) = send_single_patch(&with_cover);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"description\"\r\n\r\nNew\r\n"));
        assert!(text.contains("name=\"cover_image\""));
        assert!(!text.contains("name=\"tags\""), "{text}");
    }

    #[test]
    fn repeated_tags_and_conflicts_behave_as_expected() {
        let dir = tempfile::tempdir().unwrap();
        let cover = dir.path().join("cover.png");
        fs::write(&cover, b"png-bytes").unwrap();
        let path = cover.to_str().unwrap();

        let repeated_json = parse_update(&["--tag", "calm", "--tag", "warm"]).unwrap();
        let (_, body) = send_single_patch(&repeated_json);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"tags": ["calm", "warm"]})
        );

        let repeated_multipart =
            parse_update(&["--cover", path, "--tag", "calm", "--tag", "warm"]).unwrap();
        let (ct, body) = send_single_patch(&repeated_multipart);
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"tags\"\r\n\r\ncalm\r\n"));
        assert!(text.contains("name=\"tags\"\r\n\r\nwarm\r\n"));
        assert_eq!(text.matches("name=\"tags\"").count(), 2);

        for invalid_args in [
            &["--clear-tags", "--tag", "calm"][..],
            &["--tag", ""],
            &["--tag", "   "],
            &["--title", "   "],
            &[],
        ] {
            assert!(parse_update(invalid_args).is_err(), "{invalid_args:?}");
        }
    }
}
