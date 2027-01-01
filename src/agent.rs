mod campaign;
mod confirm;
pub(crate) mod live3;
mod phone;
mod project;
mod runs;
mod sessions;
mod transfer;
mod versions;

use crate::{Output, auth, failure};
use anyhow::{Context, Result, ensure};
use clap::{Arg, ArgAction, ArgMatches, Command};
use reqwest::blocking::{Client, RequestBuilder, Response, multipart};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    path::Path,
    sync::OnceLock,
};
use url::Url;

#[derive(Deserialize)]
struct Operation {
    command: String,
    path: String,
    method: String,
    summary: String,
    parameters: Vec<Parameter>,
    request_types: Vec<String>,
    #[serde(default)]
    body_fields: Vec<String>,
    #[serde(default)]
    body_required: bool,
}
#[derive(Deserialize)]
struct Parameter {
    name: String,
    #[serde(rename = "in")]
    location: String,
    required: bool,
    #[serde(default)]
    description: String,
    schema: Value,
}
fn operations() -> &'static [Operation] {
    static OPS: OnceLock<Vec<Operation>> = OnceLock::new();
    OPS.get_or_init(|| {
        let rows: Vec<Value> =
            serde_json::from_str(include_str!("../data/operations.json")).expect("bundled catalog");
        rows.into_iter()
            .filter(|o| {
                o["path"]
                    .as_str()
                    .is_some_and(|p| p.starts_with("/v1/agent/"))
            })
            .map(|v| serde_json::from_value(v).expect("Agent command definition"))
            .collect()
    })
}
#[cfg(test)]
mod tests;

fn arg(name: &str) -> Arg {
    Arg::new(name.to_owned()).long(name.to_owned()).num_args(1)
}
fn flag(name: &str) -> Arg {
    Arg::new(name.to_owned())
        .long(name.to_owned())
        .action(ArgAction::SetTrue)
}
fn pos(name: &str) -> Arg {
    Arg::new(name.to_owned()).required(true)
}
fn input(message: &str) -> anyhow::Error {
    failure("invalid_input", 2, message)
}
const CALL_MODE: &str = "Calls default to pipeline. Realtime mode runs sessions in every language and uses the agent's voice, prompt and tools; text conversations, agent tests and fallback calls still use the pipeline, and knowledge base documents are not used on realtime calls.";

const SESSION_CONTEXT: &str = "Enable only for a trusted endpoint. Each request can include phone numbers, dynamic variables and metadata. The default is false. OpenAI and Azure OpenAI hosts never receive this field.";

pub(crate) fn commands(mut root: Command) -> Command {
    root=root.subcommand_required(true).arg_required_else_help(true)
        .arg(flag("use-api-key").global(true).help("Use FISH_API_KEY for the team's requests"))
        .after_help("Examples:\n  fa agent phone search --country-code US --json\n  fa agent call start --help\n  fa agent call recording --help\n  fa agent sessions delete SESSION_ID --dry-run --json\n  fa agent campaign list --json\n  fa agent campaign report CAMPAIGN_ID\n  fa agent call list --campaign-id CAMPAIGN_ID --json\n  fa agent do-not-call list --help\n  fa agent list --json\n  fa agent get-live-config AGENT_ID --json\n  fa agent export AGENT_ID --live -o transfer.json\n  fa agent import transfer.json --use-api-key --dry-run\n  fa agent pull AGENT_ID --dir my-agent\n  fa agent diff --dir my-agent\n  fa agent push --dir my-agent\n\nCI (only when authorized to publish the tested draft):\n  fa agent check AGENT_ID --use-api-key --json > check.json &&\n  jq -e .publish_body check.json > publish.json &&\n  fa agent publish AGENT_ID --body publish.json --use-api-key --yes --summary --json\n\nTo restore a previous live version, see fa agent rollback --help.");
    for op in operations() {
        let mut cmd = Command::new(op.command.clone()).about(op.summary.clone());
        cmd = match op.command.as_str() {
            "preview-background-sound" => cmd.after_help("Use --json to receive the temporary audio URL and expires_at. Keep the signed URL out of logs."),
            "create-disclosure-clip" => cmd.after_help("Upload MP3, WAV, OGG or M4A (up to 10 MB and 90 seconds). Set prompt.disclosure.mode to audio and prompt.disclosure.audio_asset_id to the returned ID."),
            "delete-disclosure-clip" => cmd.after_help("Agents referencing this clip will speak their disclosure text on subsequent calls."),
            "update-draft-config" => cmd.after_help(format!("{CALL_MODE} Set mode to realtime to enable it.\n\nSet voice.additional_voices to a list of language and voice_id pairs. Omit to keep the list or use [] to clear it.\n\nFor warm transfers in confirm mode, set warm_accept_key on the destination to one digit, * or #. Use null to disable it. Send the full conversation.transfer_destinations list.\n\nFor a custom LLM, llm.custom.response_timeout_ms accepts an integer from 1000 to 60000 milliseconds or null.\n\nSet llm.custom.send_session_context to true or false alongside base_url and model. {SESSION_CONTEXT} Omit it or use null to keep the setting for the same base_url. A new URL defaults to false.")),
            "test-custom-llm-endpoint" => cmd.after_help("Sends the saved draft prompt and tools to the configured endpoint. With send_session_context enabled, the test uses sample session data."),
            _ => cmd,
        };
        for p in &op.parameters {
            let a = if p.location == "path" {
                pos(&p.name)
            } else {
                Arg::new(p.name.clone())
                    .long(p.name.replace('_', "-"))
                    .required(p.required)
            };
            if op.command == "get-agent-version" && p.name == "version_number" {
                cmd =
                    cmd.arg(a.help("Version number or live for the version serving new sessions"));
                continue;
            }
            let mut hints = Vec::new();
            if p.name == "idempotency-key" {
                hints.push(
                    "Use the same key and identical body to recover a request within 24 hours."
                        .into(),
                );
            } else if !p.description.is_empty() {
                hints.push(p.description.clone());
            }
            let shape = p.schema["anyOf"]
                .as_array()
                .and_then(|types| types.iter().find(|variant| variant["type"] != "null"))
                .unwrap_or(&p.schema);
            if let Some(allowed) = shape["enum"].as_array() {
                hints.push(format!(
                    "Values: {}.",
                    allowed
                        .iter()
                        .map(Value::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            } else if let Some(kind) = shape["type"].as_str() {
                hints.push(format!("Type: {kind}."));
            }
            if let (Some(lo), Some(hi)) = (shape.get("minimum"), shape.get("maximum")) {
                hints.push(format!("Range: {lo}–{hi}."));
            }
            if !p.schema["default"].is_null() {
                hints.push(format!("Default: {}.", p.schema["default"]));
            }
            cmd = cmd.arg(a.help(hints.join(" ")));
        }
        if op.command == "delete-agent-sessions" {
            cmd = sessions::configure(cmd);
        } else if op.request_types.iter().any(|x| x == "application/json") {
            cmd = cmd.arg(
                arg("body")
                    .required(op.body_required)
                    .value_name("FILE|-")
                    .help(format!(
                        "Read JSON from file or stdin. Fields: {}. Inspect types: fa api show {} '{}' --schema --json",
                        op.body_fields.join(", "),op.method,op.path
                    )),
            );
        } else if op.request_types.iter().any(|x| x == "multipart/form-data") {
            let ks_create = op.command == "create-knowledge-source";
            let ks_update = op.command == "update-knowledge-source";
            for field in &op.body_fields {
                let file = matches!(field.as_str(), "file" | "source");
                let mut a = arg(field).long(field.replace('_', "-"));
                if ks_create || ks_update {
                    a = match field.as_str() {
                        "source" if ks_create => a
                            .conflicts_with("url")
                            .help("Path to a UTF-8 plain-text or Markdown file (up to 1 MB); conflicts with --url"),
                        "source" => a.help("Replace content with a UTF-8 plain-text or Markdown file (up to 1 MB)"),
                        "url" => a
                            .conflicts_with("source")
                            .help("Public web page URL to import instead of --source (scheme defaults to https)"),
                        "refresh_frequency" => a
                            .value_parser(["off", "daily", "weekly"])
                            .help("Automatic web page refresh schedule (off, daily or weekly; web sources only)"),
                        "name" if ks_create => a.help("Display name (defaults to file name or page title)"),
                        "name" => a.help("New display name"),
                        "description" => a.help("Short description"),
                        "folder_id" if ks_create => a.help("Knowledge folder ID in the default workspace, or root for top level"),
                        "folder_id" => a.help("Move to a knowledge folder ID, or root to remove from its folder"),
                        "agent_id" => a.help("Create as a private source mounted on this agent's draft (omit for a shared source)"),
                        _ => a.help("Form field"),
                    };
                } else {
                    a = a.required(file && op.method == "POST").help(if file {
                        "Path to the file to upload"
                    } else {
                        "Form field"
                    });
                }
                cmd = cmd.arg(a);
            }
            if ks_create {
                cmd = cmd.group(
                    clap::ArgGroup::new("input")
                        .args(["source", "url"])
                        .required(true),
                );
            } else if ks_update {
                cmd = cmd.group(
                    clap::ArgGroup::new("changes")
                        .args(
                            op.body_fields
                                .iter()
                                .map(String::as_str)
                                .collect::<Vec<_>>(),
                        )
                        .multiple(true)
                        .required(true),
                );
            }
        }
        cmd = campaign::configure(cmd, &op.command);
        if op.command == "get-agent-session-recording" {
            cmd = cmd
                .arg(
                    arg("output")
                        .short('o')
                        .requires("track")
                        .help("Download the selected recording to a new file"),
                )
                .arg(
                    arg("track")
                        .requires("output")
                        .value_parser(["agent", "user", "human"]),
                );
        }
        let cmd = match op.command.as_str() {
            "delete" => cmd
                .about("Permanently delete an agent after confirming its current name")
                .arg(arg("confirm-name").value_name("EXACT_NAME").help("Supply the exact agent name for non-interactive deletion"))
                .after_help("In a terminal, type the exact current name when prompted. Press Ctrl-C to cancel. Scripts must use --confirm-name. There is no --yes shortcut."),
            "publish" => cmd
                .arg(flag("yes").help("Confirm publication without prompting. Required in scripts and with --body -"))
                .after_help("Publishing makes the draft live for new sessions. A body with config also updates the draft. To publish only a tested draft, pass the publish_body from a passing fa agent check as --body FILE.")
                .arg(flag("summary").help("Limit --json to version_number, is_live, config_hash and created. Full JSON is the default.")),
            "create" => cmd.after_help(format!("{CALL_MODE} Set config.mode to realtime to enable it.\n\nSet config.llm.custom.send_session_context to true to include session details. {SESSION_CONTEXT}\n\nExample:\n  echo '{{\"name\":\"Receptionist\"}}' | fa agent create --body - --json")),
            "create-test" => cmd.after_help("Example JSON body:\n  {\"name\":\"Greeting\",\"agent_ids\":[\"AGENT_ID\"],\"conversation\":[{\"role\":\"user\",\"text\":\"Hello\"}],\"expectation\":\"Greets the caller.\"}"),
            "create-phone-call" => cmd
                .arg(phone::confirm_call_arg())
                .after_help("Example JSON body:\n  {\"agent_id\":\"AGENT_ID\",\"phone_number_id\":\"NUMBER_ID\",\"to_number\":\"+12025550123\"}\nUse a published agent, an owned number, and the recipient's E.164 number.\nThis places a real, billable call. With --body -, pass --yes. In scripts, choose an idempotency key before dialing and keep it with the exact body."),
            "create-knowledge-source" => cmd.after_help(
                "Examples:\n  fa agent create-knowledge-source --source guide.md --json\n  fa agent create-knowledge-source --url https://example.com/docs --refresh-frequency weekly --json\n\nPass either --source or --url, not both. Publish after attaching a source or turning automatic refresh on or off. When follows_latest is true, new sessions use refreshed content without another publish.\nPage imports and refreshes share a 120/minute team limit (HTTP 429). Duplicate URLs return HTTP 409 with the existing knowledge_source_id.",
            ),
            "update-knowledge-source" => cmd.after_help(
                "Example:\n  fa agent update-knowledge-source SOURCE_ID --refresh-frequency daily --json\n\nOmitted fields keep their current values. File sources only accept --refresh-frequency off.",
            ),
            "search-available-phone-numbers" => cmd.after_help("Search inventory: fa agent search-available-phone-numbers --country-code US --area-code 415 --json\nInspect available_phone_numbers, then see fa agent purchase-or-import-phone-number --help for rental."),
            "purchase-or-import-phone-number" => cmd
                .arg(flag("yes").help("Confirm purchase or import without prompting. Required without a terminal and with --body -"))
                .after_help("Managed numbers (provider=twilio) charge a full month upfront and renew on the 1st (UTC); releasing later does not refund prepaid time. SIP imports (provider=sip) have no monthly rental fee.\nExample JSON body:\n  {\"provider\":\"twilio\",\"phone_number\":\"+12025550123\"}\nIf a request times out or fails with an unknown outcome, check fa agent phone list before retrying."),
            "release-phone-number" => cmd
                .arg(flag("yes").help("Confirm permanent release without prompting (prepaid monthly fees are not refunded)"))
                .after_help("Releasing a phone number is permanent and stops future monthly billing. Prepaid monthly fees are not refunded, and anyone can acquire the number afterwards."),
            _ => cmd,
        };
        root = root.subcommand(cmd);
    }
    root = phone::commands(transfer::commands(root)).subcommand(
        Command::new("get-live-config")
            .about("Read the configuration serving new sessions, even after a rollback")
            .arg(pos("agent_id"))
            .after_help("Fails if no version is live. For version metadata too, run fa agent get-agent-version AGENT_ID live --json."),
    );
    for (name, help) in [
        (
            "pull",
            "Export the agent draft and its attached tools and tests into a new directory",
        ),
        (
            "diff",
            "Compare local files with the current remote draft and resources",
        ),
        (
            "push",
            "Apply reviewed file changes to the draft and attached resources",
        ),
    ] {
        let mut cmd = Command::new(name)
            .about(help)
            .arg(arg("dir").required(true));
        if name == "pull" {
            cmd = cmd
                .arg(pos("agent_id"))
                .arg(flag("force").help("Overwrite an existing agent.json in --dir"));
        }
        if name == "diff" {
            cmd = cmd.arg(
                flag("exit-code").help("Exit with status 1 when local or remote differences exist"),
            );
        }
        if name == "push" {
            cmd = cmd.arg(flag("update-shared").help(
                "Confirm in-place updates affecting every agent using the changed tools or tests",
            ));
        }
        root = root.subcommand(cmd);
    }
    root.subcommand(Command::new("check").after_help("CI: set FISH_API_KEY for the Agent team, then run fa agent check AGENT_ID --use-api-key --json. Exit 0 requires a complete passing batch. Gate publication on success and pass .publish_body to fa agent publish with --yes in CI. Resume an existing batch with --batch ID.").about("Run attached tests against the draft and wait for every verdict; exit nonzero on failure")
        .arg(pos("agent_id")).arg(arg("batch").help("Resume an existing batch without starting another"))
        .arg(arg("timeout").default_value("600").value_parser(clap::value_parser!(u64).range(1..=86400))))
}
struct Api {
    client: Client,
    base: Url,
    token: String,
    key: bool,
    team_id: Option<String>,
}
impl Api {
    fn request(&self, method: &str, segments: &[&str]) -> Result<RequestBuilder> {
        let mut url = self.base.clone();
        let mut path = url
            .path_segments_mut()
            .map_err(|_| input("Invalid API origin"))?;
        path.pop_if_empty().extend(["v1", "agent"]);
        for part in segments {
            if part.is_empty()
                || matches!(*part, "." | "..")
                || part.contains(['/', '\\'])
                || part.chars().any(char::is_control)
            {
                return Err(input("Invalid path parameter"));
            }
            path.push(part);
        }
        drop(path);
        let req = self.client.request(method.parse()?, url);
        Ok(if self.token.is_empty() {
            req
        } else {
            req.bearer_auth(&self.token)
        })
    }
    fn send(&self, method: &str, request: RequestBuilder) -> Result<Response> {
        if method == "GET" {
            auth::checked(request.send(), "Agent lookup")
        } else {
            auth::send_once(
                request,
                "Agent operation",
                "Read the current resource before retrying.",
            )
        }
    }
    fn call(&self, method: &str, path: &[&str], body: Option<&Value>) -> Result<Value> {
        let mut req = self.request(method, path)?;
        if let Some(body) = body {
            req = req.json(body);
        }
        decode(self.send(method, req)?)
    }
    fn team(&self) -> Result<String> {
        if let Some(id) = &self.team_id {
            return Ok(id.clone());
        }
        let url = self.base.join("apikey/self")?;
        let v = decode(auth::checked(
            self.client.get(url).bearer_auth(&self.token).send(),
            "Check current team",
        )?)?;
        Ok(string(&v, "team_id")?.to_owned())
    }
}
fn decode(res: Response) -> Result<Value> {
    if res.status().as_u16() == 204 {
        return Ok(Value::Null);
    }
    res.json().context("Invalid JSON response from Agent API")
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing {key} in Agent response"))
}
fn output_for(name: &str, data: Value) -> Result<Output> {
    let human = render_agent_human(name, &data)
        .unwrap_or_else(|| serde_json::to_string_pretty(&data).unwrap_or_default());
    Ok(Output::new(data, human))
}

fn s_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
}

fn render_agent_human(name: &str, data: &Value) -> Option<String> {
    use crate::terminal::one_line;
    let items = |keys: &[&str]| -> Option<&Vec<Value>> {
        keys.iter()
            .find_map(|k| data.get(*k).and_then(Value::as_array))
    };
    match name {
        "get-campaign-report" => campaign::render_report(data),
        "preview-background-sound" => Some(format!(
            "Preview ready until {}. Use --json to retrieve the private URL.",
            one_line(s_field(data, &["expires_at"]).unwrap_or("expiry"))
        )),
        "list" => {
            let rows = items(&["items", "agents"])?;
            if rows.is_empty() {
                return Some("No agents found.".into());
            }
            let mut lines = Vec::new();
            for row in rows {
                let id = s_field(row, &["agent_id", "id"]).unwrap_or("-");
                let title = one_line(s_field(row, &["name"]).unwrap_or("(unnamed)"));
                let mut meta = Vec::new();
                if let Some(status) = s_field(row, &["status"]) {
                    meta.push(one_line(status));
                }
                if let Some(ver) = row.get("live_version").and_then(Value::as_u64) {
                    meta.push(format!("v{ver}"));
                }
                if let Some(updated) = s_field(row, &["updated_at", "created_at"]) {
                    meta.push(one_line(updated));
                }
                let suffix = if meta.is_empty() {
                    String::new()
                } else {
                    format!("  ({})", meta.join(" · "))
                };
                lines.push(format!("{id}  {title}{suffix}"));
            }
            if let Some(total) = data.get("total").and_then(Value::as_u64) {
                lines.push(format!("Total: {total}"));
            }
            Some(lines.join("\n"))
        }
        "get" => {
            let id = s_field(data, &["agent_id", "id"])?;
            let title = one_line(s_field(data, &["name"]).unwrap_or("(unnamed)"));
            let mut lines = vec![title, format!("ID: {id}")];
            if let Some(status) = s_field(data, &["status"]) {
                lines.push(format!("Status: {}", one_line(status)));
            }
            if let Some(ver) = data.get("live_version").and_then(Value::as_u64) {
                lines.push(format!("Live version: v{ver}"));
            }
            if let Some(lang) =
                s_field(data, &["language"]).or_else(|| data["config"]["language"].as_str())
            {
                lines.push(format!("Language: {}", one_line(lang)));
            }
            if let Some(updated) = s_field(data, &["updated_at", "created_at"]) {
                lines.push(format!("Updated: {}", one_line(updated)));
            }
            Some(lines.join("\n"))
        }
        "list-agent-versions" => {
            let rows = items(&["versions", "items"])?;
            if rows.is_empty() {
                return Some("No published versions.".into());
            }
            let mut lines = Vec::new();
            for row in rows {
                let ver = row
                    .get("version_number")
                    .or_else(|| row.get("version"))
                    .and_then(Value::as_u64)
                    .map(|n| format!("v{n}"))
                    .unwrap_or_else(|| "-".into());
                let live = if row["is_live"] == true {
                    " [live]"
                } else {
                    ""
                };
                let created = s_field(row, &["created_at", "published_at"])
                    .map(one_line)
                    .unwrap_or_default();
                let hash = s_field(row, &["config_hash"])
                    .map(|h| format!("  {}", one_line(&h.chars().take(12).collect::<String>())))
                    .unwrap_or_default();
                lines.push(
                    format!("{ver}{live}  {created}{hash}")
                        .trim_end()
                        .to_owned(),
                );
            }
            Some(lines.join("\n"))
        }
        "search-available-phone-numbers" => {
            let rows = items(&["available_phone_numbers", "items", "numbers"])?;
            if rows.is_empty() {
                return Some("No available phone numbers found.".into());
            }
            let mut lines = Vec::new();
            for row in rows {
                let num = s_field(row, &["phone_number", "number"]).unwrap_or("-");
                let loc = [
                    s_field(row, &["locality", "city"]),
                    s_field(row, &["region", "state"]),
                    s_field(row, &["iso_country", "country_code"]),
                ]
                .into_iter()
                .flatten()
                .map(one_line)
                .collect::<Vec<_>>()
                .join(", ");
                lines.push(if loc.is_empty() {
                    num.to_owned()
                } else {
                    format!("{num}  {loc}")
                });
            }
            Some(lines.join("\n"))
        }
        "list-phone-numbers" => {
            let rows = items(&["phone_numbers", "items"])?;
            if rows.is_empty() {
                return Some("No owned phone numbers.".into());
            }
            let mut lines = Vec::new();
            for row in rows {
                let id = s_field(row, &["phone_number_id", "id"]).unwrap_or("-");
                let num = s_field(row, &["phone_number", "number"]).unwrap_or("-");
                let label = s_field(row, &["label"]).map(one_line).unwrap_or_default();
                let agent = s_field(row, &["agent_id"]).unwrap_or("unassigned");
                lines.push(format!("{id}  {num}  {label}  agent={agent}"));
            }
            Some(lines.join("\n"))
        }
        "list-agent-sessions" => {
            let rows = items(&["sessions", "items"])?;
            if rows.is_empty() {
                return Some("No sessions found.".into());
            }
            let mut lines = Vec::new();
            for row in rows {
                let id = s_field(row, &["session_id", "id"]).unwrap_or("-");
                let status = if row["conversation_status"] == "deleted" {
                    "deleted"
                } else {
                    s_field(row, &["status"]).unwrap_or("-")
                };
                let channel = s_field(row, &["channel", "direction"]).unwrap_or("");
                let created = s_field(row, &["created_at", "started_at"]).unwrap_or("");
                lines.push(
                    format!(
                        "{id}  {}  {}  {}",
                        one_line(status),
                        one_line(channel),
                        one_line(created)
                    )
                    .trim_end()
                    .to_owned(),
                );
            }
            Some(lines.join("\n"))
        }
        "get-agent-session" => {
            let id = s_field(data, &["session_id", "id"])?;
            let mut lines = vec![format!("Session: {id}")];
            for (label, keys) in [
                ("Agent", &["agent_id"][..]),
                ("Status", &["status"]),
                ("Conversation", &["conversation_status"]),
                ("Deleted", &["deleted_at"]),
                ("Channel", &["channel", "direction"]),
                ("Started", &["started_at", "created_at"]),
                ("Ended", &["ended_at"]),
            ] {
                if let Some(v) = s_field(data, keys) {
                    lines.push(format!("{label}: {}", one_line(v)));
                }
            }
            if let Some(advice) = live3::session_advice(&data["engine_refusal"]) {
                lines.push(advice);
            }
            if let Some(dur) = data.get("duration_seconds").and_then(Value::as_f64) {
                lines.push(format!("Duration: {dur:.1} s"));
            }
            Some(lines.join("\n"))
        }
        "list-tools" => {
            let rows = items(&["tools", "items"])?;
            if rows.is_empty() {
                return Some("No tools found.".into());
            }
            let lines: Vec<_> = rows
                .iter()
                .map(|row| {
                    let id = s_field(row, &["tool_id", "id"]).unwrap_or("-");
                    let title = one_line(s_field(row, &["name"]).unwrap_or("(unnamed)"));
                    let kind = s_field(row, &["type"])
                        .map(|t| format!(" ({})", one_line(t)))
                        .unwrap_or_default();
                    format!("{id}  {title}{kind}")
                })
                .collect();
            Some(lines.join("\n"))
        }
        "list-tests" => {
            let rows = items(&["tests", "items"])?;
            if rows.is_empty() {
                return Some("No tests found.".into());
            }
            let lines: Vec<_> = rows
                .iter()
                .map(|row| {
                    let id = s_field(row, &["test_id", "id"]).unwrap_or("-");
                    let title = one_line(s_field(row, &["name"]).unwrap_or("(unnamed)"));
                    format!("{id}  {title}")
                })
                .collect();
            Some(lines.join("\n"))
        }
        "list-templates" => {
            let rows = items(&["templates", "items"])?;
            if rows.is_empty() {
                return Some("No templates found.".into());
            }
            let lines: Vec<_> = rows
                .iter()
                .map(|row| {
                    let id = s_field(row, &["template_id", "id"]).unwrap_or("-");
                    let title = one_line(s_field(row, &["name"]).unwrap_or("(unnamed)"));
                    format!("{id}  {title}")
                })
                .collect();
            Some(lines.join("\n"))
        }
        _ => None,
    }
}
fn value<'a>(m: &'a ArgMatches, name: &str) -> Option<&'a str> {
    m.get_one::<String>(name).map(String::as_str)
}
fn required<'a>(m: &'a ArgMatches, name: &str) -> &'a str {
    value(m, name).expect("required argument")
}
pub(crate) use phone::catalog_command;
pub(crate) fn execute(args: &ArgMatches) -> Result<Output> {
    let (name, m) = phone::resolve(args)?;
    confirm::preflight(
        name,
        m,
        io::stdin().is_terminal() && io::stderr().is_terminal(),
    )?;
    let op = operations().iter().find(|op| op.command == name);
    let client = auth::http()?;
    let key = m.get_flag("use-api-key");
    let (token, team_id) = if op.is_some_and(|o| o.path.ends_with("/widget")) {
        (String::new(), None)
    } else {
        let scope = match op {
            Some(o) if o.method == "GET" || o.command == "listen-to-live-agent-session" => {
                "agents:read"
            }
            Some(o) if o.command == "delete-agent-sessions" && m.get_flag("dry-run") => {
                "agents:read|agents:write"
            }
            Some(o) if o.path == "/v1/agent/sessions" => "agents:session",
            Some(o) if o.path == "/v1/agent/phone-calls" || o.path.ends_with("/end") => {
                "agents:session|agents:write"
            }
            None if matches!(
                name,
                "pull" | "diff" | "get-live-config" | "export" | "import"
            ) || (name == "check" && value(m, "batch").is_some()) =>
            {
                "agents:read"
            }
            _ => "agents:write",
        };
        auth::business_identity(key, scope)?
    };
    let api = Api {
        client,
        base: Url::parse(auth::ISSUER)?,
        token,
        key,
        team_id,
    };
    dispatch(&api, name, m, op)
}
fn dispatch(api: &Api, name: &str, m: &ArgMatches, op: Option<&Operation>) -> Result<Output> {
    dispatch_with_prompt(api, name, m, op, confirm::prompt)
}

fn dispatch_with_prompt(
    api: &Api,
    name: &str,
    m: &ArgMatches,
    op: Option<&Operation>,
    ask: impl FnOnce(&str) -> Result<String>,
) -> Result<Output> {
    if matches!(name, "export" | "import") {
        return transfer::execute(api, name, m);
    }
    if matches!(name, "pull" | "push" | "diff") {
        return project::execute(api, name, m);
    }
    if name == "check" {
        return runs::check(api, m);
    }
    if name == "get-live-config"
        || (name == "get-agent-version" && required(m, "version_number") == "live")
    {
        let mut version = versions::live(api, required(m, "agent_id"))?;
        return output_for(
            name,
            if name == "get-live-config" {
                version["config"].take()
            } else {
                version
            },
        );
    }
    let op = op.context("Unknown Agent operation")?;
    let segments: Vec<_> = op
        .path
        .trim_start_matches("/v1/agent/")
        .split('/')
        .map(|part| {
            if let Some(param) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                required(m, param)
            } else {
                part
            }
        })
        .collect();
    let mut req = api.request(&op.method, &segments)?;
    for p in &op.parameters {
        if let Some(v) = value(m, &p.name) {
            match p.location.as_str() {
                "query" => req = req.query(&[(&p.name, v)]),
                "header" => req = req.header(&p.name, v),
                _ => {}
            }
        }
    }
    if name == "delete-agent-sessions" {
        return sessions::execute(api, req, m, ask);
    }
    // Build one payload for both the prompt and the write. Never reopen a
    // reviewed body or consume stdin twice, including through phone aliases.
    let mut payload = match name {
        "create-phone-call" | "purchase-or-import-phone-number" | "update-phone-number" => {
            phone::body(m)?
        }
        _ => None,
    };
    if payload.is_none() && op.request_types.iter().any(|s| s == "application/json") {
        payload = value(m, "body").map(crate::read_json).transpose()?;
    }
    confirm::operation(api, name, m, payload.as_ref(), ask)?;
    if let Some(body) = payload {
        req = req.json(&body);
    }
    if name == "create-phone-call" {
        return phone::place_call(req, m);
    }
    if op.request_types.iter().any(|s| s == "multipart/form-data") {
        validate_knowledge_source(name, m)?;
        let mut form = multipart::Form::new();
        for field in &op.body_fields {
            if let Some(v) = value(m, field) {
                form = if matches!(field.as_str(), "source" | "file") {
                    form.file(field.clone(), v)?
                } else if field == "url" {
                    form.text(field.clone(), v.trim().to_owned())
                } else {
                    form.text(field.clone(), v.to_owned())
                };
            }
        }
        req = req.multipart(form);
    }
    let dest = if name == "get-agent-session-recording" {
        value(m, "output").map(Path::new)
    } else {
        None
    };
    if dest.is_some_and(Path::exists) {
        return Err(input("Recording output already exists"));
    }
    if name == "export-campaign" {
        return campaign::export(api, req, Path::new(required(m, "output")));
    }
    let response = if name == "create-knowledge-source" {
        auth::send_once(
            req,
            "Create knowledge source",
            "Check 'fa agent list-knowledge-sources' before retrying.",
        )?
    } else if name == "purchase-or-import-phone-number" {
        auth::send_once(
            req,
            "Purchase or import phone number",
            "Check owned numbers with 'fa agent phone list' before retrying.",
        )?
    } else {
        api.send(&op.method, req)?
    };
    let data = decode(response)?;
    if op.path.starts_with("/v1/agent/campaigns") || op.path.starts_with("/v1/agent/do-not-call") {
        return campaign::result(name, data);
    }
    if let Some(dest) = dest {
        let role = required(m, "track");
        let track = data["tracks"]
            .as_array()
            .and_then(|a| a.iter().find(|v| v["role"] == role && v["url"].is_string()))
            .context("Recording track is not ready")?;
        let url = Url::parse(string(track, "url")?)?;
        ensure!(url.scheme() == "https", "Invalid recording URL");
        // Signed media URL uses no team credentials. Do not include it in error diagnostics.
        let mut audio = auth::checked(
            auth::download_client().build()?.get(url).send(),
            "Download recording",
        )?;
        let dir = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let bytes = io::copy(&mut audio, &mut temp)?;
        ensure!(bytes > 0, "Empty recording");
        crate::persist_output(temp, dest, false)?;
        let human = format!(
            "Saved {role} recording to {} ({bytes} bytes)",
            crate::terminal::one_line(&dest.display().to_string())
        );
        return Ok(Output::new(
            json!({"path":dest,"bytes":bytes,"track":role}),
            human,
        ));
    }
    if name == "publish" {
        return versions::publish_output(data, m.get_flag("summary"));
    }
    output_for(name, data)
}

fn validate_knowledge_source(name: &str, m: &ArgMatches) -> Result<()> {
    if !matches!(name, "create-knowledge-source" | "update-knowledge-source") {
        return Ok(());
    }
    if name == "create-knowledge-source" {
        if value(m, "source").is_some() && value(m, "url").is_some() {
            return Err(input("Pass either --source or --url, not both."));
        }
        if let Some(raw) = value(m, "url") {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(input("Supply a valid public web page URL for --url."));
            }
            let parsed = if let Some((scheme, _)) = trimmed.split_once("://") {
                if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                    return Err(input(
                        "Use an HTTP or HTTPS URL. Without a scheme, the server assumes HTTPS.",
                    ));
                }
                Url::parse(trimmed)
            } else {
                Url::parse(&format!("https://{trimmed}"))
            };
            let Ok(parsed) = parsed else {
                return Err(input("Supply a valid public web page URL for --url."));
            };
            if !matches!(parsed.scheme(), "http" | "https")
                || parsed.host_str().is_none()
                || !parsed.username().is_empty()
                || parsed.password().is_some()
            {
                return Err(input("Supply a valid public web page URL for --url."));
            }
        }
    }
    if value(m, "source").is_some()
        && matches!(value(m, "refresh_frequency"), Some("daily" | "weekly"))
    {
        return Err(input(
            "--refresh-frequency daily or weekly is only supported for web page sources (use off or omit it with --source).",
        ));
    }
    Ok(())
}
