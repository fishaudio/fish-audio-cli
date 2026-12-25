mod usage;
use super::{Access, route};
use crate::{Output, auth, failure, production};
use anyhow::{Context, Result};
use clap::Args;
use reqwest::blocking::{Client, RequestBuilder, multipart};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use url::Url;
pub(crate) use usage::Usage;

#[derive(Args, Default)]
#[command(
    after_help = "Examples:\n  fa api call GET /model --query page_size=1\n  fa api call GET '/wallet/{user_id}/package' --param user_id=self --use-api-key\n  fa api call GET /v1/audit-logs --query limit=1 --use-api-key --json\n  fa api show POST /v1/auth/tokens\n\nUse the exact template from 'fa api list'. 'fa api show' lists credentials and dedicated commands."
)]
pub(crate) struct Call {
    pub(super) method: String,
    pub(super) path: String,
    /// Fill a path parameter, e.g. --param user_id=self
    #[arg(long, value_name = "NAME=VALUE")]
    param: Vec<String>,
    /// Set a documented query parameter; repeat for additional parameters
    #[arg(long, value_name = "NAME=VALUE")]
    query: Vec<String>,
    /// Set a documented header, e.g. --header origin=https://example.com
    #[arg(long, value_name = "NAME=VALUE")]
    header: Vec<String>,
    /// Read the JSON request body from a file, or - for stdin
    #[arg(long, value_name = "FILE|-", conflicts_with_all = ["field", "file"])]
    body: Option<String>,
    #[arg(skip)]
    json_body: Option<Value>,
    /// Add a text field to a multipart request; repeat for lists
    #[arg(long, value_name = "NAME=VALUE")]
    field: Vec<String>,
    /// Attach a local file to a multipart request; repeat for voice samples
    #[arg(long, value_name = "NAME=PATH")]
    file: Vec<String>,
    /// Use FISH_API_KEY for this request
    #[arg(long)]
    use_api_key: bool,
    /// Confirm deletion or revocation
    #[arg(long)]
    yes: bool,
}

fn invalid(message: &str) -> anyhow::Error {
    failure("invalid_input", 2, message)
}

fn pair(value: &str) -> Result<(&str, &str)> {
    value
        .split_once('=')
        .filter(|(name, _)| !name.is_empty())
        .ok_or_else(|| invalid("Expected NAME=VALUE."))
}

fn parameters<'a>(
    op: &Value,
    location: &str,
    values: &'a [String],
) -> Result<Vec<(&'a str, &'a str)>> {
    let declared = op["parameters"].as_array().unwrap();
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in values {
        let (name, value) = pair(entry)?;
        let Some(param) = declared
            .iter()
            .find(|p| p["in"] == location && p["name"] == name)
        else {
            return Err(invalid(&format!(
                "Unknown {location} parameter '{name}'. See 'fa api show'."
            )));
        };
        if !seen.insert(name) && param["repeatable"] != true {
            return Err(invalid(&format!("Repeated {location} parameter '{name}'.")));
        }
        result.push((name, value));
    }
    for p in declared
        .iter()
        .filter(|p| p["in"] == location && (location == "path" || p["required"] == true))
    {
        let name = p["name"].as_str().unwrap();
        if !seen.contains(name) {
            return Err(invalid(&format!("Missing {location} parameter '{name}'.")));
        }
    }
    Ok(result)
}

fn required_fields(schema: &Value, mut present: impl FnMut(&str) -> bool) -> Result<()> {
    for name in schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !present(name) {
            return Err(invalid(&format!("Missing body field '{name}'.")));
        }
    }
    Ok(())
}

impl Call {
    fn request(&self, op: &Value, client: &Client, mut url: Url) -> Result<RequestBuilder> {
        let path: BTreeMap<_, _> = parameters(op, "path", &self.param)?.into_iter().collect();
        {
            let mut segments = url.path_segments_mut().expect("HTTP API origin");
            segments.pop_if_empty();
            for segment in self.path.trim_start_matches('/').split('/') {
                if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    let value = path[name];
                    if value.is_empty()
                        || matches!(value, "." | "..")
                        || value.contains(['/', '\\', '%'])
                        || value.chars().any(char::is_control)
                    {
                        return Err(invalid(&format!("Invalid path segment for '{name}'.")));
                    }
                    segments.push(value);
                } else {
                    segments.push(segment);
                }
            }
        }
        let query = parameters(op, "query", &self.query)?;
        let mut req = client
            .request(op["method"].as_str().unwrap().parse()?, url)
            .query(&query);
        for (name, value) in parameters(op, "header", &self.header)? {
            let v = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| invalid("Invalid header value."))?;
            req = req.header(name, v);
        }
        if let Some(data) = &self.json_body {
            return Ok(req.json(data));
        }
        if let Some(path) = &self.body {
            let schema = &op["input"]["application/json"];
            if schema.is_null() {
                if self.path == "/model" && op["method"] == "POST" {
                    return Err(invalid(
                        "Voice creation requires multipart input. Use 'fa voice create' or --file voices=sample.wav with --field for text fields.",
                    ));
                }
                return Err(invalid("This operation does not accept a JSON body."));
            }
            let data = crate::read_json(path).map_err(|_| {
                invalid("Cannot read JSON body. Check the file path and JSON syntax.")
            })?;
            if !data.is_object() {
                return Err(invalid("Supply a JSON object."));
            }
            required_fields(schema, |name| data.get(name).is_some())?;
            return Ok(req.json(&data));
        }
        if !self.field.is_empty() || !self.file.is_empty() {
            let schema = &op["input"]["multipart/form-data"];
            if schema.is_null() {
                return Err(invalid("This operation does not accept multipart input."));
            }
            let mut form = multipart::Form::new();
            let mut names = Vec::new();
            for (items, file) in [(&self.field, false), (&self.file, true)] {
                for entry in items {
                    let (name, value) = pair(entry)?;
                    if !schema["fields"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|f| f == name)
                        || matches!(name, "voices" | "cover_image") != file
                    {
                        return Err(invalid(&format!(
                            "Invalid multipart field or input type for '{name}'."
                        )));
                    }
                    form = if file {
                        form.file(name.to_owned(), value)
                            .map_err(|_| invalid(&format!("Cannot read the file for '{name}'.")))?
                    } else {
                        form.text(name.to_owned(), value.to_owned())
                    };
                    names.push(name);
                }
            }
            required_fields(schema, |name| names.contains(&name))?;
            return Ok(req.multipart(form));
        }
        if op["body_required"] == true {
            return Err(invalid(
                "A request body is required. See 'fa api show' for fields.",
            ));
        }
        Ok(req)
    }

    pub(super) fn execute(mut self, op: &Value) -> Result<Output> {
        if !self.use_api_key && auth::can_fallback_to_env_api_key()? {
            let method = op["method"].as_str().unwrap_or_default();
            if let Ok(r) = route(method, &self.path, op)
                && matches!(r.credential, Access::ApiKey | Access::DeviceOrApiKey)
            {
                self.use_api_key = true;
            }
        }
        self.call_at(
            op,
            &auth::http()?,
            Url::parse(auth::ISSUER)?,
            production::api_key,
        )
    }

    fn call_at(
        &self,
        op: &Value,
        client: &Client,
        base: Url,
        key: impl FnOnce() -> Result<String>,
    ) -> Result<Output> {
        let method = op["method"].as_str().unwrap();
        let route = route(method, &self.path, op)?;
        if !route.api_call {
            return Err(failure(
                "dedicated_command",
                2,
                &format!("Use '{}'. Run it with --help for arguments.", route.command),
            ));
        }
        if (method == "DELETE" || self.path == "/apikey/revoke") && !self.yes {
            return Err(invalid("Add --yes to confirm this deletion or revocation."));
        }
        let req = self.request(op, client, base)?;
        let token = match (route.credential, self.use_api_key) {
            (Access::Public, true) => {
                return Err(invalid("This operation is public. Omit --use-api-key."));
            }
            (Access::Public | Access::OptionalApiKey, false) => None,
            (_, true) => Some(key()?),
            (Access::ApiKey, false) => {
                return Err(failure(
                    "api_key_required",
                    3,
                    &format!(
                        "Use --use-api-key with FISH_API_KEY. Required: {}.",
                        route.api_key_permission
                    ),
                ));
            }
            (Access::DeviceOrApiKey, false) => Some(auth::business_key(false, "")?),
        };
        let req = if let Some(token) = token {
            req.bearer_auth(token)
        } else {
            req
        };
        let mut output = send(req, method)?;
        if self.path == "/v1/agent/background-sounds/{asset_id}/preview" {
            output.human = "Use --json to retrieve the private preview URL.".into();
        }
        Ok(output)
    }
}

fn send(req: RequestBuilder, method: &str) -> Result<Output> {
    let response = if method == "GET" {
        auth::checked(req.send(), "Public API lookup")?
    } else {
        auth::send_once(
            req,
            "Public API operation",
            "Verify the result before retrying.",
        )?
    };
    let status = response.status();
    let bytes = response.bytes().context("Incomplete public API response")?;
    let value = if bytes.is_empty() {
        json!({"http_status":status.as_u16()})
    } else {
        serde_json::from_slice(&bytes).context("Invalid JSON response from the public API")?
    };
    let human = serde_json::to_string_pretty(&value)?;
    Ok(Output::new(value, human))
}

#[cfg(test)]
mod tests;

impl Call {
    fn named(method: &str, path: &str, use_api_key: bool) -> Self {
        Self {
            method: method.into(),
            path: path.into(),
            use_api_key,
            ..Default::default()
        }
    }
    fn dispatch(self) -> Result<Output> {
        let operations: Vec<Value> =
            serde_json::from_str(include_str!("../../data/operations.json"))?;
        let op = super::find(&operations, &self.method, &self.path)?;
        self.execute(op)
    }
}

#[derive(Args)]
pub(crate) struct WalletPlan {
    /// Read FISH_API_KEY instead of the device key. Requires billing:read
    #[arg(long)]
    use_api_key: bool,
}
impl WalletPlan {
    pub(crate) fn execute(self) -> Result<Output> {
        let mut call = Call::named("GET", "/wallet/{user_id}/package", self.use_api_key);
        call.param.push("user_id=self".into());
        let mut out = call.dispatch()?;
        out.human = format_plan(&out.data);
        Ok(out)
    }
}

fn format_plan(data: &Value) -> String {
    use crate::terminal::one_line;
    let Some(obj) = data.as_object() else {
        return serde_json::to_string_pretty(data).unwrap_or_default();
    };
    let mut lines = Vec::new();
    for (label, keys) in [
        ("Plan", &["type", "plan", "tier", "name"][..]),
        ("Status", &["status"]),
        ("Balance", &["balance"]),
        ("Total", &["total"]),
        ("Created", &["created_at"]),
        ("Expires", &["finished_at", "expires_at", "period_end"]),
    ] {
        if let Some(val) = keys
            .iter()
            .find_map(|k| obj.get(*k))
            .filter(|v| !v.is_null())
        {
            let text = match val {
                Value::String(s) => one_line(s),
                other => one_line(&other.to_string()),
            };
            if !text.is_empty() {
                lines.push(format!("{label}: {text}"));
            }
        }
    }
    if lines.is_empty() {
        serde_json::to_string_pretty(data).unwrap_or_default()
    } else {
        lines.join("\n")
    }
}

#[derive(Args)]
#[command(
    after_help = "Example: fa audit list --since 2026-12-01T00:00:00Z --limit 25 --use-api-key --json\nPass the next cursor with --cursor to read another page."
)]
pub(crate) struct Audit {
    #[arg(long)]
    since: Option<String>,
    #[arg(long)]
    cursor: Option<String>,
    #[arg(long)]
    limit: Option<u32>,
    #[arg(long)]
    category: Option<String>,
    #[arg(long)]
    action: Option<String>,
    #[arg(long)]
    outcome: Option<String>,
    #[arg(long)]
    team_id: Option<String>,
    /// Filter by product slug, e.g. fish_audio,fish_ai. Repeat or separate with commas
    #[arg(long, value_delimiter = ',', value_parser = clap::builder::NonEmptyStringValueParser::new())]
    product: Vec<String>,
    /// Use FISH_API_KEY with audit_log:read (requires a team with audit logs)
    #[arg(long)]
    use_api_key: bool,
}
impl Audit {
    fn into_call(self) -> Call {
        let mut call = Call::named("GET", "/v1/audit-logs", self.use_api_key);
        for (name, value) in [
            ("since", self.since),
            ("cursor", self.cursor),
            ("limit", self.limit.map(|n| n.to_string())),
            ("category", self.category),
            ("action", self.action),
            ("outcome", self.outcome),
            (
                "product",
                (!self.product.is_empty()).then(|| self.product.join(",")),
            ),
            ("team_id", self.team_id),
        ] {
            if let Some(value) = value {
                call.query.push(format!("{name}={value}"));
            }
        }
        call
    }

    pub(crate) fn execute(self) -> Result<Output> {
        let mut out = self.into_call().dispatch()?;
        out.human = format_audit(&out.data);
        Ok(out)
    }
}

fn format_audit(data: &Value) -> String {
    use crate::terminal::one_line;
    let Some(items) = data.get("items").and_then(Value::as_array) else {
        return serde_json::to_string_pretty(data).unwrap_or_default();
    };
    if items.is_empty() {
        return "No audit events found.".into();
    }
    let mut lines = Vec::new();
    for row in items {
        let ts = row["created_at"]
            .as_str()
            .or_else(|| row["timestamp"].as_str())
            .map(one_line)
            .unwrap_or_else(|| "-".into());
        let cat = row["category"].as_str().map(one_line).unwrap_or_default();
        let action = row["action"].as_str().map(one_line).unwrap_or_default();
        let outcome = row["outcome"].as_str().map(one_line).unwrap_or_default();
        let id = row["id"].as_str().map(one_line).unwrap_or_default();
        let op = match (cat.is_empty(), action.is_empty()) {
            (false, false) => format!("{cat}.{action}"),
            (false, true) => cat,
            (true, false) => action,
            (true, true) => "-".into(),
        };
        let product = row["product"].as_str().map(one_line).unwrap_or_default();
        lines.push(
            format!("{ts}  {op}  {outcome}  {id}  {product}")
                .trim_end()
                .to_owned(),
        );
    }
    if let Some(cursor) = data["next_cursor"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("Next cursor: {}", one_line(cursor)));
    }
    lines.join("\n")
}

#[derive(Args)]
#[command(
    after_help = "Example: fa auth token mint --scope tts:write --ttl-seconds 60 --use-api-key --json\nJSON stdout includes the new secret. Pass it directly to the intended client."
)]
pub(crate) struct Mint {
    /// Repeat to grant multiple scopes supported by the parent key
    #[arg(long, required = true)]
    scope: Vec<String>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(30..=900))]
    ttl_seconds: Option<u32>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(60..=14400))]
    max_session_duration_seconds: Option<u32>,
    #[arg(long)]
    allowed_origin: Vec<String>,
    #[arg(long)]
    end_user_id: Option<String>,
    /// Use FISH_API_KEY with tokens:mint and each requested scope
    #[arg(long)]
    use_api_key: bool,
}
impl Mint {
    fn into_call(self) -> Call {
        let mut call = Call::named("POST", "/v1/auth/tokens", self.use_api_key);
        let mut body = json!({"scopes":self.scope, "single_use":true});
        if let Some(ttl) = self.ttl_seconds {
            body["ttl_seconds"] = json!(ttl);
        }
        if let Some(duration) = self.max_session_duration_seconds {
            body["max_session_duration_seconds"] = json!(duration);
        }
        if !self.allowed_origin.is_empty() {
            body["allowed_origins"] = json!(self.allowed_origin);
        }
        if let Some(id) = self.end_user_id {
            body["end_user_id"] = json!(id);
        }
        call.json_body = Some(body);
        call
    }

    pub(crate) fn execute(self) -> Result<Output> {
        let mut result = self.into_call().dispatch()?;
        result.human = format!(
            "Minted single-use token {} (expires {}).",
            result.data["token_id"].as_str().unwrap_or(""),
            result.data["expires_at"].as_str().unwrap_or("")
        );
        Ok(result)
    }
}

#[derive(Args)]
#[command(
    after_help = "Example: fa auth revoke-exposed --stdin --yes < exposed-keys.txt\nSupply one key per line. HTTP 202 acknowledges receipt; invalid and already-revoked keys receive the same acknowledgement."
)]
pub(crate) struct Revoke {
    /// Read one exposed credential per line from a redirected input stream
    #[arg(long, required_unless_present = "file", conflicts_with = "file")]
    stdin: bool,
    /// Read one exposed credential per line from a local file
    #[arg(long)]
    file: Option<std::path::PathBuf>,
    /// Confirm submission without an interactive prompt
    #[arg(long)]
    yes: bool,
}
impl Revoke {
    pub(crate) fn execute(self) -> Result<Output> {
        use std::io::{self, IsTerminal, Read, Write};
        if self.stdin && io::stdin().is_terminal() {
            return Err(invalid(
                "Redirect a file or pipe into --stdin so the keys are not echoed.",
            ));
        }
        if !self.yes {
            if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
                return Err(invalid("Confirm with --yes when using redirected input."));
            }
            eprint!("Submit these keys for permanent revocation? Type revoke to continue: ");
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if answer.trim() != "revoke" {
                return Err(invalid("Revocation cancelled."));
            }
        }
        let source: Box<dyn Read> = match self.file {
            Some(path) => {
                Box::new(std::fs::File::open(path).context("Cannot open credential file")?)
            }
            None => Box::new(io::stdin().lock()),
        };
        let mut input = String::new();
        source
            .take(258001)
            .read_to_string(&mut input)
            .context("Cannot read credential input")?;
        let keys: Vec<_> = input
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if input.len() > 258000
            || keys.is_empty()
            || keys.len() > 1000
            || keys.iter().any(|key| key.len() > 256)
        {
            return Err(invalid(
                "Supply 1 to 1000 keys, one per line, up to 256 bytes each.",
            ));
        }
        let mut call = Call::named("POST", "/apikey/revoke", false);
        call.yes = true;
        call.json_body = Some(json!({"credentials":keys}));
        let mut result = call.dispatch()?;
        result.human = "Revocation report accepted.".into();
        Ok(result)
    }
}
