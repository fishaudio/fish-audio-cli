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
    /// Replace model tags (repeat to set several)
    #[arg(long)]
    tag: Vec<String>,
}
impl Metadata {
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
                mut metadata,
            } => {
                if title.is_none()
                    && metadata.description.is_none()
                    && metadata.cover.is_none()
                    && metadata.visibility.is_none()
                    && metadata.tag.is_empty()
                    && !clear_tags
                {
                    return Err(invalid("Specify at least one model field to update."));
                }
                if title.as_ref().is_some_and(|v| v.trim().is_empty()) {
                    return Err(invalid("Use a nonempty model title."));
                }
                if metadata.tag.is_empty() && !clear_tags {
                    // The public PATCH endpoint treats omitted tags as an empty list.
                    let data = lookup(&id, key, Duration::from_secs(20))?;
                    metadata.tag = serde_json::from_value(data["tags"].clone()).context(
                        "Could not read current model tags. Supply --tag or --clear-tags explicitly.",
                    )?;
                }
                let mut call = Call::named("PATCH", "/model/{id}", key);
                call.param.push(format!("id={id}"));
                if let Some(title) = title {
                    call.field.push(format!("title={title}"));
                }
                metadata.apply(&mut call);
                if call.field.is_empty() && call.file.is_empty() {
                    call.json_body = Some(json!({"tags":[]}));
                }
                call.dispatch()?;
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
