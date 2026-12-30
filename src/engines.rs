use crate::{Output, auth, failure, terminal::one_line};
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::{Value, json};

pub(crate) const DEFAULT_TTS: &str = "s3-pro";
pub(crate) const DEFAULT_ASR: &str = "transcribe-2-pro";
pub(crate) const DEFAULT_LIVE_ASR: &str = "transcribe-stream-2";

pub(crate) const TTS_MODELS: [&str; 7] = [
    DEFAULT_TTS,
    "s3-pro-free",
    "s2.1-pro",
    "s2.1-pro-free",
    "s2-pro",
    "s1",
    "drama-3",
];
pub(crate) const ASR_MODELS: [&str; 5] = [
    "transcribe-1",
    "transcribe-1-pro",
    DEFAULT_ASR,
    "transcribe-stream-1",
    DEFAULT_LIVE_ASR,
];

#[derive(Args)]
#[command(after_help = "Examples:
  fa models
  fa models get s3-pro --json
  fa tts models
  fa asr models

Use --model for an engine and --voice for a speaker from 'fa voice list'.
Public catalog entries are combined with realtime ASR engines known to this CLI.
For the team's language models, run 'fa agent list-llm-models'.")]
pub(crate) struct Catalog {
    #[command(subcommand)]
    action: Option<CatalogAction>,
    /// Use FISH_API_KEY for online catalog requests (anonymous by default)
    #[arg(long, global = true)]
    use_api_key: bool,
}

#[derive(Subcommand)]
enum CatalogAction {
    /// List speech engines (the default)
    List,
    /// Inspect a speech engine. Use --json for raw catalog parameters and pricing
    Get {
        /// Model ID from fa models, such as s3-pro or transcribe-2-pro
        id: String,
    },
}

impl Catalog {
    pub(crate) fn execute(self) -> Result<Output> {
        Models {
            id: match self.action {
                Some(CatalogAction::Get { id }) => Some(id),
                _ => None,
            },
            source: Source::Catalog,
            use_api_key: self.use_api_key,
        }
        .execute(Task::All)
    }
}

#[derive(Subcommand)]
pub(crate) enum TtsAction {
    /// List synthesis engines or inspect one by ID
    Models(Models),
}

#[derive(Clone, Copy, ValueEnum)]
enum Source {
    Catalog,
    Elevenlabs,
}

#[derive(Args)]
#[command(
    after_help = "Examples:\n  fa tts models\n  fa tts models s3-pro --json\n  fa tts models --source elevenlabs --json\nPass an engine ID to fa tts --model. For a voice ID, use fa voice list."
)]
pub(crate) struct Models {
    /// Show the metadata reported by the selected catalog for this engine
    id: Option<String>,
    /// Fish Audio catalog (anonymous) or its ElevenLabs-compatible view (sign-in required)
    #[arg(long, value_enum, default_value = "catalog")]
    source: Source,
    /// Use FISH_API_KEY for the selected Fish Audio endpoint
    #[arg(long)]
    use_api_key: bool,
}

#[derive(clap::Subcommand)]
pub(crate) enum AsrAction {
    /// List file and realtime speech recognition engines, or inspect one
    #[command(
        after_help = "Examples:\n  fa asr models\n  fa asr models transcribe-2-pro --json\nRealtime engines come from this CLI. Use them with --live or --mic."
    )]
    Models {
        /// Show the metadata for one recognition model
        id: Option<String>,
        /// Send FISH_API_KEY with the catalog request
        #[arg(long)]
        use_api_key: bool,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Task {
    All,
    Tts,
    Asr,
}

impl Task {
    fn command(self) -> &'static str {
        match self {
            Self::All => "fa models",
            Self::Tts => "fa tts models",
            Self::Asr => "fa asr models",
        }
    }

    fn matches(self, arch: &Value) -> bool {
        let has = |name: &str, value: &str| {
            arch[name]
                .as_array()
                .is_some_and(|items| items.iter().any(|x| x == value))
        };
        let audio = |name| has(name, "speech") || has(name, "audio");
        match self {
            Self::All => Self::Tts.matches(arch) || Self::Asr.matches(arch),
            Self::Tts => has("input_modalities", "text") && audio("output_modalities"),
            Self::Asr => audio("input_modalities") && has("output_modalities", "text"),
        }
    }
}

impl AsrAction {
    pub(crate) fn execute(self) -> Result<Output> {
        let Self::Models { id, use_api_key } = self;
        Models {
            id,
            source: Source::Catalog,
            use_api_key,
        }
        .execute(Task::Asr)
    }
}

#[derive(Serialize)]
struct Engine<'a> {
    id: &'a str,
    name: &'a str,
    task: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<&'static str>,
    source: &'static str,
    is_default: bool,
    deprecated: bool,
    supported_by_cli: bool,
    metadata: Option<&'a Value>,
}

// Some catalog entries put a status notice after the model summary.
// A mention of a deprecated option or another model is not a status notice.
fn has_deprecation_notice(text: &str) -> bool {
    // Keep accepting the original leading label, including free-form suffixes.
    if text.trim_start().starts_with("Deprecated") {
        return true;
    }
    text.split(['.', '!', '?', '\n']).any(|sentence| {
        sentence
            .split([',', ':', ';'])
            .next()
            .is_some_and(|label| label.trim().eq_ignore_ascii_case("deprecated"))
    })
}

impl<'a> Engine<'a> {
    fn new(id: &'a str, tts: bool, source: &'static str, metadata: Option<&'a Value>) -> Self {
        let (task, mode, default, supported_by_cli) = if tts {
            ("tts", None, DEFAULT_TTS, TTS_MODELS.contains(&id))
        } else if id.starts_with("transcribe-stream-") {
            (
                "asr",
                Some("live"),
                DEFAULT_LIVE_ASR,
                ASR_MODELS.contains(&id),
            )
        } else {
            ("asr", Some("file"), DEFAULT_ASR, ASR_MODELS.contains(&id))
        };
        Self {
            id,
            task,
            mode,
            source,
            is_default: id == default,
            // The catalog sometimes only marks deprecated models in the description.
            deprecated: metadata.is_some_and(|row| {
                row["deprecated"].as_bool().unwrap_or_else(|| {
                    row["description"]
                        .as_str()
                        .is_some_and(has_deprecation_notice)
                })
            }),
            supported_by_cli,
            metadata,
            name: metadata.and_then(|row| row["name"].as_str()).unwrap_or(id),
        }
    }

    fn label(&self) -> &'static str {
        match self.mode {
            Some("file") => "ASR file",
            Some("live") => "ASR live",
            _ => "TTS",
        }
    }

    fn description(&self) -> String {
        match self.metadata {
            None => {
                "Realtime transcription from a recording or microphone. Listed by this CLI.".into()
            }
            Some(data) => one_line(data["description"].as_str().unwrap_or(self.name)),
        }
    }

    fn status(&self) -> &'static str {
        if !self.supported_by_cli {
            "Unsupported by CLI"
        } else if self.deprecated {
            "Deprecated"
        } else if self.is_default {
            "Default"
        } else {
            ""
        }
    }

    fn detail(&self) -> Output {
        let mut lines = vec![
            format!("{}  {}  {}", one_line(self.id), self.label(), self.status())
                .trim_end()
                .to_owned(),
        ];
        if self.name != self.id {
            lines.push(one_line(self.name));
        }
        let description = self.description();
        if description != one_line(self.name) && !description.is_empty() {
            lines.push(description);
        }
        if let Some(params) = self
            .metadata
            .and_then(|m| m["supported_parameters"].as_array())
        {
            let names = params
                .iter()
                .filter_map(Value::as_str)
                .map(one_line)
                .collect::<Vec<_>>()
                .join(", ");
            if !names.is_empty() {
                lines.push(format!("Catalog parameters: {names}"));
            }
        }
        if self.supported_by_cli {
            let command = match self.mode {
                Some("file") => "fa asr FILE",
                Some("live") => "fa asr --live FILE",
                _ => "fa tts TEXT",
            };
            lines.push(format!("Use: {command} --model {}", self.id));
        } else {
            lines.push("Check for an update with 'fa update --check'.".into());
        }
        if self.metadata.is_some_and(|m| !m["pricing"].is_null()) {
            lines.push("Use --json for catalog pricing and raw metadata.".into());
        }
        Output::new(json!(self), lines.join("\n"))
    }
}

fn live_engines() -> impl Iterator<Item = Engine<'static>> {
    ASR_MODELS
        .into_iter()
        .filter(|id| id.starts_with("transcribe-stream-"))
        .map(|id| Engine::new(id, false, "cli", None))
}

impl Source {
    fn rows(self, task: Task, data: &Value) -> Result<Vec<Engine<'_>>> {
        let rows = match self {
            Self::Catalog => &data["data"],
            Self::Elevenlabs => data,
        }
        .as_array()
        .context("Invalid model catalog response")?;
        let mut models = Vec::new();
        for row in rows {
            let (id, tts, source) = match self {
                Self::Catalog => {
                    let arch = &row["architecture"];
                    if !task.matches(arch) {
                        continue;
                    }
                    (
                        row["id"]
                            .as_str()
                            .and_then(|id| id.strip_prefix("fish-audio/")),
                        Task::Tts.matches(arch),
                        "catalog",
                    )
                }
                Self::Elevenlabs => {
                    if row["can_do_text_to_speech"] != true {
                        continue;
                    }
                    (row["model_id"].as_str(), true, "elevenlabs")
                }
            };
            let id = id
                .filter(|id| !id.trim().is_empty())
                .context("Missing Fish Audio model ID")?;
            models.push(Engine::new(id, tts, source, Some(row)));
        }
        if task != Task::Tts && matches!(self, Self::Catalog) {
            for live in live_engines() {
                if !models.iter().any(|row| row.id == live.id) {
                    models.push(live);
                }
            }
        }
        Ok(models)
    }
}

impl Models {
    pub(crate) fn execute(self, task: Task) -> Result<Output> {
        self.fetch(task, &auth::http()?, auth::ISSUER, |explicit| {
            auth::business_key(explicit, "")
        })
    }

    fn fetch(
        self,
        task: Task,
        client: &reqwest::blocking::Client,
        base: &str,
        key: impl FnOnce(bool) -> Result<String>,
    ) -> Result<Output> {
        let id = self
            .id
            .as_deref()
            .map(|v| v.strip_prefix("fish-audio/").unwrap_or(v));
        if id.is_some_and(|id| id.trim().is_empty()) {
            return Err(failure(
                "invalid_input",
                2,
                "Choose a model ID from 'fa models'.",
            ));
        }
        if id.is_some_and(crate::valid_id) {
            return Err(failure(
                "invalid_input",
                2,
                "That looks like a voice ID. Use 'fa voice get ID' for a speaker, or 'fa models' for speech engines.",
            ));
        }
        let include_live = task != Task::Tts && matches!(self.source, Source::Catalog);
        if include_live
            && let Some(id) = id
            && let Some(engine) = live_engines().find(|engine| engine.id == id)
        {
            return Ok(engine.detail());
        }
        let req = match self.source {
            Source::Catalog => {
                let req = client.get(format!("{base}/compat/v1/models"));
                if self.use_api_key {
                    req.bearer_auth(key(true)?)
                } else {
                    req
                }
            }
            Source::Elevenlabs => client
                .get(format!("{base}/compat/elevenlabs/v1/models"))
                .header("xi-api-key", key(self.use_api_key)?),
        };
        let data = auth::checked(req.send(), "Speech model catalog")?.json()?;
        let rows = self.source.rows(task, &data)?;
        if let Some(id) = id {
            let row = rows.iter().find(|row| row.id == id).ok_or_else(|| {
                failure("model_not_found", 2, &format!(
                    "Unknown speech engine. Run '{}' to list IDs. For speakers, use 'fa voice list'.",
                    task.command()
                ))
            })?;
            return Ok(row.detail());
        }
        let width = rows.iter().map(|r| r.id.len()).max().unwrap_or(0).max(8);
        let mut lines = vec![format!(
            "{:<width$}  {:<9}  {:<10}  {}",
            "MODEL ID", "TASK", "SOURCE", "STATUS"
        )];
        for row in &rows {
            let line = format!(
                "{:<width$}  {:<9}  {:<10}  {}",
                one_line(row.id),
                row.label(),
                match row.source {
                    "cli" => "CLI",
                    "elevenlabs" => "ElevenLabs",
                    _ => "Catalog",
                },
                row.status()
            );
            lines.push(line.trim_end().to_owned());
        }
        if rows.is_empty() {
            lines.push("No matching engines.".into());
        }
        let help = match self.source {
            Source::Elevenlabs => "fa tts models ID --source elevenlabs",
            Source::Catalog => "fa models get ID",
        };
        lines.push(format!("\nDetails: {help}   Speakers: fa voice list"));
        Ok(Output::new(json!({"items":rows}), lines.join("\n")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_catalogs_send_only_the_credential_the_selected_provider_expects() {
        use std::{thread, time::Duration};
        use tiny_http::{Response, Server};

        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for (source, explicit, task, path, auth_header, xi_header) in [
            (
                Source::Catalog,
                false,
                Task::Asr,
                "/compat/v1/models",
                None,
                None,
            ),
            (
                Source::Catalog,
                true,
                Task::Tts,
                "/compat/v1/models",
                Some("Bearer fixture"),
                None,
            ),
            (
                Source::Elevenlabs,
                false,
                Task::Tts,
                "/compat/elevenlabs/v1/models",
                None,
                Some("fixture"),
            ),
            (
                Source::Elevenlabs,
                true,
                Task::Tts,
                "/compat/elevenlabs/v1/models",
                None,
                Some("fixture"),
            ),
        ] {
            let response = match source {
                Source::Catalog => json!({"data": [
                    {"id":"fish-audio/s3-pro","architecture":{"input_modalities":["text"],"output_modalities":["speech"]}},
                    {"id":"fish-audio/transcribe-2-pro","architecture":{"input_modalities":["audio"],"output_modalities":["text"]}}
                ]}),
                Source::Elevenlabs => json!([{"model_id":"s3-pro","can_do_text_to_speech":true}]),
            };
            thread::scope(|scope| {
                scope.spawn(|| {
                    let req = server
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap()
                        .unwrap();
                    assert_eq!(req.method().as_str(), "GET");
                    assert_eq!(req.url(), path);
                    let header = |name| {
                        req.headers()
                            .iter()
                            .find(|h| h.field.equiv(name))
                            .map(|h| h.value.as_str())
                    };
                    assert_eq!(header("Authorization"), auth_header);
                    assert_eq!(header("xi-api-key"), xi_header);
                    req.respond(Response::from_string(response.to_string()))
                        .unwrap();
                });
                let command = Models {
                    id: None,
                    source,
                    use_api_key: explicit,
                };
                let result = command
                    .fetch(task, &client, &base, |requested_explicit| {
                        assert!(
                            auth_header.is_some() || xi_header.is_some(),
                            "anonymous lookup read a credential"
                        );
                        assert_eq!(requested_explicit, explicit);
                        Ok("fixture".to_owned())
                    })
                    .unwrap();
                let items = result.data["items"].as_array().unwrap();
                assert_eq!(items.len(), if task == Task::Asr { 3 } else { 1 });
                if task == Task::Asr {
                    assert_eq!(items[1]["source"], "cli");
                    assert_eq!(items[2]["mode"], "live");
                    assert_eq!(items[2]["is_default"], true);
                }
                assert_eq!(
                    items[0]["id"],
                    if task == Task::Asr {
                        "transcribe-2-pro"
                    } else {
                        "s3-pro"
                    }
                );
            });
        }
    }

    #[test]
    fn filter_by_capabilities_and_keep_new_engine_metadata() {
        let data = json!({"data":[{"id":"fish-audio/future","architecture":{"input_modalities":["text"],"output_modalities":["speech"]},"pricing":{"prompt":"1"}},{"id":"fish-audio/asr","architecture":{"input_modalities":["audio"],"output_modalities":["text"]}}]});
        let rows = Source::Catalog.rows(Task::Tts, &data).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "future");
        assert!(!rows[0].supported_by_cli);
        assert_eq!(rows[0].metadata.unwrap()["pricing"]["prompt"], "1");
        let asr = Source::Catalog.rows(Task::Asr, &data).unwrap();
        assert_eq!(asr.len(), 3);
        assert_eq!(asr[0].id, "asr");
        let provider = json!([{"model_id":"new","can_do_text_to_speech":true},{"model_id":"asr","can_do_text_to_speech":false}]);
        let rows = Source::Elevenlabs.rows(Task::Tts, &provider).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "new");
    }

    #[test]
    fn combined_catalog_and_shortcuts_agree_on_ids_and_sources() {
        let data = json!({"data":[
            {"id":"fish-audio/s3-pro","description":"Recommended","pricing":{"prompt":"0.000015"},"architecture":{"input_modalities":["text"],"output_modalities":["audio"]}},
            {"id":"fish-audio/transcribe-2-pro","architecture":{"input_modalities":["speech"],"output_modalities":["text"]}},
            {"id":"fish-audio/transcribe-stream-2","name":"Live","architecture":{"input_modalities":["audio"],"output_modalities":["text"]}},
            {"id":"fish-audio/future","architecture":{"input_modalities":["text"],"output_modalities":["text"]}}
        ]});
        let all = Source::Catalog.rows(Task::All, &data).unwrap();
        assert_eq!(all.len(), 4);
        assert_eq!(
            all[0].detail().data["metadata"]["pricing"]["prompt"],
            "0.000015"
        );
        assert_eq!(all[1].mode, Some("file"));
        assert_eq!(all[2].mode, Some("live"));
        assert!(all[2].is_default);
        assert_eq!(all[2].source, "catalog");
        assert_eq!(all[3].source, "cli");
        for (task, name) in [(Task::Tts, "tts"), (Task::Asr, "asr")] {
            let subset = Source::Catalog.rows(task, &data).unwrap();
            let expected = all.iter().filter(|e| e.task == name).collect::<Vec<_>>();
            assert_eq!(json!(subset), json!(expected));
        }
    }
    #[test]
    fn deprecated_engines_are_marked_in_text_and_json() {
        let metadata = json!({"description":"Deprecated, use the replacement instead."});
        let item = Engine::new("s1", true, "catalog", Some(&metadata));
        assert_eq!(item.status(), "Deprecated");
        assert_eq!(item.detail().data["deprecated"], true);
        assert!(has_deprecation_notice("  Deprecated since 2026"));
        let metadata = json!({"deprecated":true});
        assert!(Engine::new("s1", true, "catalog", Some(&metadata)).deprecated);
        assert!(!Engine::new("s3-pro", true, "catalog", None).deprecated);
    }

    #[test]
    fn retirement_notice_after_the_model_summary_marks_only_that_engine() {
        let description =
            "Speech-to-text with per-segment timestamps. Deprecated, retiring 2026-12-31.";
        let metadata = json!({"description": description});
        let engine = Engine::new("transcribe-1", false, "catalog", Some(&metadata));
        assert_eq!(engine.status(), "Deprecated");
        assert_eq!(json!(engine)["deprecated"], true);
        assert_eq!(engine.detail().data["deprecated"], true);

        for metadata in [
            json!({"description": description, "deprecated": false}),
            json!({"description": "Use instead of a deprecated model."}),
            json!({"description": "Not deprecated. Deprecated options remain supported."}),
        ] {
            let current = Engine::new("transcribe-1-pro", false, "catalog", Some(&metadata));
            assert!(!current.deprecated);
        }
    }

    #[test]
    fn only_speech_engine_ids_are_accepted_by_the_catalog() {
        let data = json!({"data":[{"id":"other/engine","architecture":{"input_modalities":["text"],"output_modalities":["speech"]}}]});
        assert!(Source::Catalog.rows(Task::All, &data).is_err());
    }
}
