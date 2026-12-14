use crate::{Output, auth, failure, terminal::one_line};
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

pub(crate) const TTS_MODELS: [&str; 7] = [
    "s3-pro",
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
    "transcribe-2-pro",
    "transcribe-stream-1",
    "transcribe-stream-2",
];

#[derive(Subcommand)]
pub(crate) enum TtsAction {
    /// List live TTS engine IDs, or inspect one model
    Models(Models),
}

#[derive(Clone, Copy, ValueEnum)]
enum Source {
    Openai,
    Elevenlabs,
}

#[derive(Args)]
#[command(
    after_help = "Examples:\n  fa tts models\n  fa tts models s3-pro --json\n  fa tts models --source elevenlabs --json\nPass an engine ID to fa tts --model. For a voice ID, use fa voice list."
)]
pub(crate) struct Models {
    /// Show the metadata reported by the selected catalog for this engine
    id: Option<String>,
    /// Fish Audio compatibility catalog. OpenAI supports anonymous discovery
    #[arg(long, value_enum, default_value = "openai")]
    source: Source,
    /// Use FISH_API_KEY. ElevenLabs otherwise uses the signed-in device key
    #[arg(long)]
    use_api_key: bool,
}

#[derive(clap::Subcommand)]
pub(crate) enum AsrAction {
    /// List speech recognition engines in the public compatibility catalog
    #[command(
        after_help = "Examples:\n  fa asr models\n  fa asr models transcribe-2-pro --json\nFor realtime WebSocket models see fa asr --help."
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
    Tts,
    Asr,
}

impl Task {
    fn command(self) -> &'static str {
        match self {
            Self::Tts => "tts",
            Self::Asr => "asr",
        }
    }

    fn supported(self, id: &str) -> bool {
        match self {
            Self::Tts => TTS_MODELS.contains(&id),
            Self::Asr => ASR_MODELS.contains(&id),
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
            source: Source::Openai,
            use_api_key,
        }
        .execute(Task::Asr)
    }
}

impl Source {
    fn rows(self, task: Task, data: &Value) -> Result<Vec<Value>> {
        let rows = match self {
            Self::Openai => &data["data"],
            Self::Elevenlabs => data,
        }
        .as_array()
        .context("Invalid model catalog response")?;
        let mut models = Vec::new();
        for row in rows {
            let engine = match self {
                Self::Openai => {
                    if !task.matches(&row["architecture"]) {
                        continue;
                    }
                    row["id"]
                        .as_str()
                        .and_then(|id| id.strip_prefix("fish-audio/"))
                }
                Self::Elevenlabs => {
                    if row["can_do_text_to_speech"] != true {
                        continue;
                    }
                    row["model_id"].as_str()
                }
            }
            .context("Missing Fish Audio model ID")?;
            models.push(json!({
                "id": engine,
                "name": row["name"],
                "supported_by_cli": task.supported(engine),
                "metadata": row,
            }));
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
        let (source, req) = match self.source {
            Source::Openai => {
                let req = client.get(format!("{base}/compat/v1/models"));
                (
                    "openai",
                    if self.use_api_key {
                        req.bearer_auth(key(true)?)
                    } else {
                        req
                    },
                )
            }
            Source::Elevenlabs => (
                "elevenlabs",
                client
                    .get(format!("{base}/compat/elevenlabs/v1/models"))
                    .header("xi-api-key", key(self.use_api_key)?),
            ),
        };
        let data = auth::checked(req.send(), "Speech model catalog")?.json()?;
        let rows = self.source.rows(task, &data)?;
        if let Some(id) = self.id {
            let row = rows
                .into_iter()
                .find(|row| row["id"] == id)
                .ok_or_else(|| {
                    failure(
                        "model_not_found",
                        2,
                        &format!(
                            "Unknown {} model in this catalog. Run 'fa {} models' to list IDs.",
                            task.command(),
                            task.command()
                        ),
                    )
                })?;
            let human = serde_json::to_string_pretty(&row)?;
            return Ok(Output::new(row, human));
        }
        let human = rows
            .iter()
            .map(|row| {
                format!(
                    "{:<15}  {}{}",
                    one_line(row["id"].as_str().unwrap()),
                    one_line(
                        row["metadata"]["description"]
                            .as_str()
                            .or(row["name"].as_str())
                            .unwrap_or("")
                    ),
                    if row["supported_by_cli"] == true {
                        ""
                    } else {
                        " (unsupported by this CLI version)"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Output::new(json!({"source":source,"items":rows}), human))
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
                Source::Openai,
                false,
                Task::Asr,
                "/compat/v1/models",
                None,
                None,
            ),
            (
                Source::Openai,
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
                Source::Openai => json!({"data": [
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
                assert_eq!(items.len(), 1);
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
        let rows = Source::Openai.rows(Task::Tts, &data).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "future");
        assert_eq!(rows[0]["supported_by_cli"], false);
        assert_eq!(rows[0]["metadata"]["pricing"]["prompt"], "1");
        let asr = Source::Openai.rows(Task::Asr, &data).unwrap();
        assert_eq!(asr.len(), 1);
        assert_eq!(asr[0]["id"], "asr");
        let rows=Source::Elevenlabs.rows(Task::Tts, &json!([{"model_id":"new","can_do_text_to_speech":true},{"model_id":"asr","can_do_text_to_speech":false}])).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "new");
    }
}
