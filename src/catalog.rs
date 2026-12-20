mod call;
use super::{Api, Output, failure};
use anyhow::Result;
pub(crate) use call::models::Models;
pub(super) use call::{Audit, Call, Mint, Revoke, Usage, WalletPlan};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    Public,
    OptionalApiKey,
    ApiKey,
    DeviceOrApiKey,
}

#[derive(Serialize)]
struct Route {
    command: String,
    credential: Access,
    api_key_permission: &'static str,
    api_call: bool,
}

fn route(method: &str, path: &str, op: &Value) -> Result<Route> {
    use Access::*;
    let get = method == "GET";
    let team = DeviceOrApiKey;
    let (command, credential, permission, raw) = if path.starts_with("/v1/agent/") {
        let name = op["command"].as_str().expect("bundled Agent command");
        let (access, scope) = match (method, path) {
            ("GET", "/v1/agent/agents/{agent_id}/widget") => (Public, "none"),
            ("POST", "/v1/agent/sessions") => (team, "agents:session"),
            ("POST", "/v1/agent/phone-calls" | "/v1/agent/sessions/{session_id}/end") => {
                (team, "agents:session or agents:write")
            }
            ("POST", "/v1/agent/sessions/{session_id}/listen") => (DeviceOrApiKey, "agents:read"),
            _ if get => (team, "agents:read"),
            _ => (team, "agents:write"),
        };
        let command = crate::agent::catalog_command(name);
        (command, access, scope, get && name != "export-campaign")
    } else if path.starts_with("/v1/pronunciation-dictionaries") {
        let version = path.contains("/versions");
        let action = match method {
            "GET" if path.ends_with("/compare") => "compare",
            "GET" if path.ends_with('}') => "get",
            "GET" => "list",
            "POST" if version => "publish",
            "POST" => "create",
            "PATCH" => "update",
            "DELETE" => "archive",
            _ => unreachable!("bundled dictionary operation"),
        };
        let noun = if version {
            "dictionary version"
        } else {
            "dictionary"
        };
        (
            format!("fa {noun} {action}"),
            team,
            if get {
                "models:read or tts:write"
            } else {
                "models:write"
            },
            true,
        )
    } else {
        match (method, path) {
            ("GET", "/v1/audit-logs") => (
                "fa audit list --use-api-key".into(),
                ApiKey,
                "audit_log:read on a scoped key created by an owner or admin of a team with audit logs enabled",
                true,
            ),
            ("GET", "/v1/billing/usage") => ("fa billing usage".into(), team, "billing:read", true),
            ("GET", "/v1/asr/realtime") => ("fa asr --live".into(), team, "stt:write", false),
            ("GET", "/wallet/{user_id}/package") => {
                ("fa billing plan".into(), team, "billing:read", true)
            }
            ("GET", "/wallet/{user_id}/api-credit") => {
                ("fa billing balance".into(), team, "billing:read", true)
            }
            ("GET", "/apikey/self") => {
                ("fa auth key-info".into(), ApiKey, "any valid API key", true)
            }
            ("POST", "/apikey/revoke") => (
                "fa auth revoke-exposed".into(),
                Public,
                "none; submit exposed credentials in the request body",
                true,
            ),
            ("POST", "/v1/auth/tokens") => (
                "fa auth token mint --use-api-key".into(),
                ApiKey,
                "tokens:mint and the requested scopes on a scoped key",
                true,
            ),
            ("GET", "/model") => (
                "fa voice list".into(),
                OptionalApiKey,
                "models:read for authenticated lookup",
                true,
            ),
            ("GET", "/model/{id}") => (
                "fa voice get".into(),
                OptionalApiKey,
                "models:read or tts:write for authenticated lookup",
                true,
            ),
            ("POST", "/model") => ("fa model create".into(), team, "models:write", true),
            ("PATCH", "/model/{id}") => ("fa model update".into(), team, "models:write", true),
            ("DELETE", "/model/{id}") => ("fa model delete".into(), team, "models:write", true),
            ("POST", "/v1/asr") => ("fa asr".into(), team, "stt:write", false),
            ("POST", "/v1/voice-design") => {
                ("fa voice design".into(), team, "voice_design:write", false)
            }
            ("POST", "/v1/audio/infill") => ("fa audio infill".into(), team, "tts:write", false),
            ("POST", "/v1/tts") => ("fa tts".into(), team, "tts:write", false),
            ("POST", "/v1/tts/stream/with-timestamp") => {
                ("fa tts --timestamps".into(), team, "tts:write", false)
            }
            ("GET", "/v1/tts/live/with-timestamp") => {
                ("fa tts --live".into(), DeviceOrApiKey, "tts:write", false)
            }
            _ => anyhow::bail!("No CLI mapping for {method} {path}"),
        }
    };
    Ok(Route {
        command,
        credential,
        api_key_permission: permission,
        api_call: raw,
    })
}

fn find<'a>(ops: &'a [Value], method: &str, path: &str) -> Result<&'a Value> {
    ops.iter()
        .find(|op| op["method"] == method.to_ascii_uppercase() && op["path"] == path)
        .ok_or_else(|| {
            failure(
                "unknown_operation",
                2,
                "Use 'fa api list' and copy the method and path template exactly.",
            )
        })
}

fn protocols() -> Vec<Value> {
    [
        ("/v1/tts/live", "fa tts --websocket", "tts:write", "tts-live"),
        ("/v1/tts/live/with-timestamp", "fa tts --live", "tts:write", "text-to-speech-live-with-timestamps"),
        ("/v1/asr/realtime", "fa asr --live", "stt:write", "asr-realtime"),
        ("/v1/duplex/converse", "fa duplex converse", "realtime:write", "duplex-api-converse")
    ].into_iter().map(|(path,command,scope,page)| {
        let group=if path.ends_with("with-timestamp") {"openapi-v1"} else {"websocket"};
        serde_json::json!({"method":"WS","path":path,"cli":{"command":command,"api_key_permission":scope,"credential":"device_or_api_key"},
            "docs":format!("https://docs.fish.audio/api-reference/endpoint/{group}/{page}")})
    }).collect()
}

fn schema(content: &Value, definitions: &Value) -> Result<Value> {
    fn collect(
        node: &Value,
        definitions: &Value,
        selected: &mut serde_json::Map<String, Value>,
    ) -> Result<()> {
        match node {
            Value::Object(map) => {
                if let Some(name) = node["$ref"]
                    .as_str()
                    .and_then(|r| r.strip_prefix("#/components/schemas/"))
                    && !selected.contains_key(name)
                {
                    let def = definitions
                        .get(name)
                        .ok_or_else(|| anyhow::anyhow!("Missing schema {name}"))?;
                    selected.insert(name.to_owned(), def.clone());
                    collect(def, definitions, selected)?;
                }
                for value in map.values() {
                    collect(value, definitions, selected)?;
                }
            }
            Value::Array(items) => {
                for value in items {
                    collect(value, definitions, selected)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut selected = serde_json::Map::new();
    collect(content, definitions, &mut selected)?;
    Ok(serde_json::json!({"content":content,"components":{"schemas":selected}}))
}

pub(super) fn execute(action: Api) -> Result<Output> {
    let mut ops: Vec<Value> = serde_json::from_str(include_str!("../data/operations.json"))?;
    fn describe(op: &mut Value) -> Result<()> {
        op["cli"] = serde_json::to_value(route(
            op["method"].as_str().unwrap(),
            op["path"].as_str().unwrap(),
            op,
        )?)?;
        Ok(())
    }
    match action {
        Api::Protocols => {
            let items = protocols();
            let lines = items
                .iter()
                .map(|op| {
                    format!(
                        "WS {}  {}",
                        op["path"].as_str().unwrap(),
                        op["cli"]["command"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(Value::Array(items), lines))
        }
        Api::Show { method, path, .. } if method.eq_ignore_ascii_case("WS") => {
            let op = protocols()
                .into_iter()
                .find(|op| op["path"] == path)
                .ok_or_else(|| {
                    failure(
                        "unknown_operation",
                        2,
                        "Use 'fa api protocols' for WebSocket paths.",
                    )
                })?;
            let line = serde_json::to_string_pretty(&op)?;
            Ok(Output::new(op, line))
        }
        Api::List => {
            ops.iter_mut().try_for_each(describe)?;
            let rows = ops
                .iter()
                .map(|op| {
                    format!(
                        "{} {}",
                        op["method"].as_str().unwrap(),
                        op["path"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output::new(Value::Array(ops), rows))
        }
        Api::Show {
            method,
            path,
            schema,
        } => {
            let mut op = find(&ops, &method, &path)?.clone();
            describe(&mut op)?;
            if schema {
                let bundle: Value = serde_json::from_str(include_str!("../data/schemas.json"))?;
                let key = format!("{} {path}", method.to_ascii_uppercase());
                let definitions = &bundle["components"]["schemas"];
                op["request_schema"] = self::schema(&bundle["operations"][&key], definitions)?;
                op["response_schema"] = self::schema(&bundle["responses"][&key], definitions)?;
            }
            let human = serde_json::to_string_pretty(&op)?;
            Ok(Output::new(op, human))
        }
        Api::Call(args) => {
            let op = find(&ops, &args.method, &args.path)?;
            args.execute(op)
        }
    }
}
