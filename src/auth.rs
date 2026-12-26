mod storage;
use super::{Auth, Output, failure, failure_with_meta, sanitize_diagnostic};
use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use storage::Session;
pub(crate) use storage::ensure_private_dir;
use tiny_http::{Header, Method, Server};
use url::Url;

pub(crate) const ISSUER: &str = "https://api.fish.audio";
const CLIENT_ID: &str = "fish-audio-cli";
pub(crate) const READ: &str = "cli:read";
pub(crate) const USE: &str = "cli:use";
// Old sessions keep their original grants until the user signs in again.
pub(crate) const LEGACY_BALANCE: &str = "cli:read-team-api-balance";
pub(crate) const LEGACY_TOP_UP: &str = "cli:create-team-api-credit-checkout";

#[derive(Serialize, Deserialize)]
struct Device {
    expires_at: u64,
    revocation_token: String,
    team_id: String,
    mode: String,
    key_id: Option<String>,
    api_key: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Credentials {
    #[serde(default)]
    device: Option<Device>,
    scope: String,
    access_token: String,
    refresh_token: String,
    expires_at: u64,
}
#[derive(Deserialize)]
struct Grant {
    device_expires_at: Option<u64>,
    device: Option<Device>,
    access_token: String,
    refresh_token: String,
    token_type: String,
    scope: String,
    expires_in: u64,
}
#[derive(Serialize, Deserialize)]
struct Identity {
    user_id: String,
    email: String,
    team_id: String,
    team_name: String,
}
impl Identity {
    fn output(&self, device: Option<&Device>) -> Output {
        let mut data = json!(self);
        if let Some(device) = device {
            data["device"] = json!({"key_id": device.key_id, "scopes":device.scopes, "expires_at":device.expires_at, "mode":device.mode});
        }
        Output::new(
            data,
            format!(
                "{}\nTeam: {} ({})",
                self.email, self.team_name, self.team_id
            ),
        )
    }
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
fn login_required() -> anyhow::Error {
    failure(
        "login_required",
        3,
        "Sign in with 'fa auth login' or set FISH_API_KEY.",
    )
}

fn invalid_credentials() -> anyhow::Error {
    failure(
        "invalid_credentials",
        3,
        "Stored session is unreadable. Sign in again.",
    )
}

const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn user_agent() -> String {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        arch => arch,
    };
    format!(
        "fish-audio-cli/{} ({}; {arch})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    )
}

// Signed downloads may be hosted outside the Fish Audio API.
pub(crate) fn download_client() -> reqwest::blocking::ClientBuilder {
    Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_TIMEOUT)
}

pub(crate) fn http() -> Result<Client> {
    Ok(download_client().user_agent(user_agent()).build()?)
}
pub(crate) fn checked(result: reqwest::Result<Response>, step: &str) -> Result<Response> {
    let res = result.map_err(|_| {
        failure(
            "connection_failed",
            5,
            &format!("{step}: connection failed."),
        )
    })?;
    check_status(res, step)
}

#[derive(Default)]
pub(crate) struct HttpMeta {
    pub(crate) request_id: Option<String>,
    pub(crate) upstream_code: Option<String>,
    pub(crate) required_scope: Option<String>,
    pub(crate) retry_after: Option<String>,
    knowledge_source_id: Option<String>,
}

impl HttpMeta {
    pub(crate) fn failure(
        self,
        code: &'static str,
        exit: u8,
        message: String,
        status: u16,
        issues: Vec<ValidationIssue>,
    ) -> anyhow::Error {
        anyhow!(super::Failure(
            code,
            exit,
            message,
            Some(status),
            self.request_id,
            self.upstream_code,
            super::FailureDetails {
                issues,
                retry_after: self.retry_after,
                knowledge_source_id: self.knowledge_source_id,
                ..Default::default()
            }
        ))
    }
}

pub(crate) fn extract_headers(headers: &reqwest::header::HeaderMap) -> HttpMeta {
    let clean = |name: &str, max: usize| {
        headers
            .get(name)?
            .to_str()
            .ok()
            .map(sanitize_diagnostic)
            .filter(|s| !s.is_empty() && s.chars().count() <= max)
    };
    let request_id = ["x-request-id", "x-fish-trace-id", "cf-ray"]
        .into_iter()
        .find_map(|name| headers.get(name)?.to_str().ok())
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 96
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
        })
        .map(sanitize_diagnostic);
    HttpMeta {
        request_id,
        upstream_code: clean("x-fish-error-code", 64),
        required_scope: clean("x-fish-required-scope", 128),
        retry_after: clean("retry-after", 32),
        knowledge_source_id: None,
    }
}

pub(crate) fn extract_body_detail(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        if let Some(detail) = extract_json_detail(&value) {
            let cleaned = sanitize_diagnostic(&detail);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?.trim();
    if text.is_empty()
        || text.starts_with(['{', '[', '<'])
        || text.to_ascii_lowercase().starts_with("<!doctype")
    {
        return None;
    }
    let cleaned = sanitize_diagnostic(text);
    (!cleaned.is_empty()).then_some(cleaned)
}

fn extract_json_detail(value: &Value) -> Option<String> {
    if let Some(msg) = value
        .get("message")
        .or_else(|| value.get("reason"))
        .or_else(|| value.get("error_description"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Some(msg.to_owned());
    }
    if let Some(err) = value.get("error") {
        if let Some(msg) = err
            .get("message")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return Some(msg.to_owned());
        }
        if let Some(msg) = err.as_str().filter(|s| !s.trim().is_empty()) {
            return Some(msg.to_owned());
        }
    }
    if let Some(detail) = value.get("detail") {
        if let Some(msg) = detail.as_str().filter(|s| !s.trim().is_empty()) {
            return Some(msg.to_owned());
        }
        if detail.is_array() {
            return validation_issues(value).first().map(ToString::to_string);
        }
    }
    None
}

#[derive(Debug, Serialize)]
pub(crate) struct ValidationIssue {
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    message: String,
}

impl std::fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(field) = &self.field {
            write!(f, "{field}: ")?;
        }
        f.write_str(&self.message)
    }
}

// Only emit diagnostic fields. Validation frameworks can echo the entire input in other keys.
fn validation_issues(body: &Value) -> Vec<ValidationIssue> {
    let rows = body["errors"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .or_else(|| body["detail"].as_array());
    rows.into_iter()
        .flatten()
        .filter_map(|item| {
            let text = |key: &str| {
                item.get(key)?
                    .as_str()
                    .map(sanitize_diagnostic)
                    .filter(|s| !s.is_empty())
            };
            let field = text("field").or_else(|| {
                let path = item["loc"]
                    .as_array()?
                    .iter()
                    .filter_map(|p| {
                        p.as_str()
                            .map(str::to_owned)
                            .or_else(|| p.as_u64().map(|n| n.to_string()))
                    })
                    .collect::<Vec<_>>()
                    .join(".");
                (!path.is_empty()).then(|| sanitize_diagnostic(&path))
            });
            Some(ValidationIssue {
                field,
                location: text("in"),
                code: text("code").or_else(|| text("type")),
                message: text("message").or_else(|| text("msg"))?,
            })
        })
        .collect()
}

fn read_error_bytes(res: Response) -> Vec<u8> {
    let mut buf = Vec::new();
    let limit = if matches!(res.status().as_u16(), 400 | 422) {
        64 * 1024
    } else {
        16 * 1024
    };
    let _ = res.take(limit + 1).read_to_end(&mut buf);
    if buf.len() as u64 > limit {
        buf.clear();
    }
    buf
}

fn append_sentence(message: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    if !message.ends_with(' ') {
        message.push(' ');
    }
    message.push_str(text);
    if !text.ends_with(['.', '!', '?']) {
        message.push('.');
    }
}

fn error_response(res: Response) -> (HttpMeta, Vec<u8>) {
    let mut meta = extract_headers(res.headers());
    let token_error = res.url().path() == "/v1/auth/tokens";
    let body = read_error_bytes(res);
    // Token errors may carry the machine-readable code only in the body.
    if token_error
        && meta.upstream_code.is_none()
        && let Ok(value) = serde_json::from_slice::<Value>(&body)
        && let Some(code) = value["code"].as_str()
        && (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        meta.upstream_code = Some(sanitize_diagnostic(code));
    }
    (meta, body)
}

fn check_status(res: Response, step: &str) -> Result<Response> {
    let status = res.status();
    if status.is_success() {
        crate::update::notice::record_response();
        return Ok(res);
    }
    let agent_rejection = status.as_u16() == 422 && res.url().path().starts_with("/v1/agent/");
    let knowledge_source = res.url().path() == "/v1/agent/knowledge-sources";
    let (mut meta, body) = error_response(res);
    if agent_rejection
        && let Some(error) =
            crate::agent::live3::setup_error(&body, step, meta.request_id.as_deref())
    {
        return Err(error);
    }
    if knowledge_source
        && status == reqwest::StatusCode::CONFLICT
        && let Ok(value) = serde_json::from_slice::<Value>(&body)
        && value["reason"] == "knowledge_source_url_exists"
    {
        meta.upstream_code
            .get_or_insert_with(|| "knowledge_source_url_exists".into());
        // This value also appears in a copyable command. Only accept a single, safe ID.
        if let Some(id) = value["knowledge_source_id"].as_str()
            && (1..=128).contains(&id.len())
            && id.as_bytes()[0].is_ascii_alphanumeric()
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            && sanitize_diagnostic(id) == id
        {
            meta.knowledge_source_id = Some(id.to_owned());
        }
    }
    if status.as_u16() == 400
        && serde_json::from_slice::<Value>(&body)
            .ok()
            .is_some_and(|v| v["error"] == "invalid_grant")
    {
        return Err(failure_with_meta(
            "login_required",
            3,
            "Authorization expired. Sign in with 'fa auth login'.".into(),
            Some(400),
            meta.request_id,
            meta.upstream_code,
        ));
    }
    let detail = extract_body_detail(&body);
    if status.as_u16() == 402 {
        let mut message =
            format!("{step}: the team has insufficient available API credit or a billing hold.");
        if let Some(detail) = &detail {
            append_sentence(&mut message, detail);
        }
        if let Some(id) = &meta.request_id {
            append_sentence(&mut message, &format!("Request ID {id}"));
        }
        return Err(failure_with_meta(
            "insufficient_credit",
            4,
            message,
            Some(402),
            meta.request_id,
            meta.upstream_code,
        ));
    }
    let auth = status.as_u16() == 401 || status.as_u16() == 403;
    let transient = status.is_server_error() || status.as_u16() == 429;
    let (code, exit) = if auth {
        ("authorization_failed", 3)
    } else if transient {
        ("service_unavailable", 5)
    } else {
        ("request_failed", 1)
    };
    let mut message = format!("{step}: HTTP {status}.");
    if let Some(id) = &meta.knowledge_source_id {
        append_sentence(
            &mut message,
            &format!(
                "This page already exists. Inspect it with 'fa agent get-knowledge-source {id}' before reusing it."
            ),
        );
    } else if let Some(detail) = &detail {
        append_sentence(&mut message, detail);
    }
    if knowledge_source && status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        append_sentence(
            &mut message,
            "Page imports and refreshes share a team limit of 120/minute. Wait, then check 'fa agent list-knowledge-sources' before retrying.",
        );
    }
    if auth {
        if let Some(scope) = &meta.required_scope {
            append_sentence(&mut message, &format!("Required scope: {scope}"));
        }
        append_sentence(
            &mut message,
            "Check the credential and its permissions for the selected team.",
        );
    }
    if transient && let Some(retry_after) = &meta.retry_after {
        append_sentence(&mut message, &format!("Retry-After: {retry_after}"));
    }
    if let Some(id) = &meta.request_id {
        append_sentence(&mut message, &format!("Request ID {id}"));
    }
    let issues = if matches!(status.as_u16(), 400 | 422) {
        serde_json::from_slice::<Value>(&body)
            .map(|v| validation_issues(&v))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Err(meta.failure(code, exit, message, status.as_u16(), issues))
}
fn request_grant(
    client: &Client,
    issuer: &str,
    params: &[(&str, &str)],
    timeout: Duration,
) -> Result<Grant> {
    let url = format!("{issuer}/oauth/token");
    let started = Instant::now();
    let send = || {
        client
            .post(&url)
            .form(params)
            .timeout(timeout.saturating_sub(started.elapsed()))
            .send()
    };
    let response = match send() {
        // A connect failure occurs before the token POST is sent. A lost
        // response could already have consumed the code or rotated the token.
        Err(e) if e.is_connect() && started.elapsed() + Duration::from_millis(250) < timeout => {
            std::thread::sleep(Duration::from_millis(250));
            send()
        }
        other => other,
    };
    let (step, recovery) = if params.contains(&("grant_type", "authorization_code")) {
        (
            "Browser approval received. Token exchange",
            "Run 'fa auth login' again for a new authorization code.",
        )
    } else {
        ("Session refresh", "Retry the command.")
    };
    let map_error = |e: reqwest::Error| {
        let (code, reason) = if e.is_timeout() {
            ("token_timeout", "timed out waiting for the token endpoint")
        } else if e.is_connect() {
            (
                "token_connect_failed",
                "could not establish a connection to the token endpoint. Check network and proxy settings",
            )
        } else {
            (
                "token_response_lost",
                "did not receive a complete response from the token endpoint",
            )
        };
        failure(code, 5, &format!("{step}: {reason}. {recovery}"))
    };
    let response = check_status(response.map_err(map_error)?, step)?;
    let bytes = response.bytes().map_err(map_error)?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid token response. {recovery}"))
}

fn exchange(
    client: &Client,
    issuer: &str,
    expected_scope: &str,
    previous_device: Option<Device>,
    params: &[(&str, &str)],
) -> Result<Credentials> {
    let g = request_grant(client, issuer, params, HTTP_TIMEOUT)?;
    if g.token_type != "Bearer"
        || g.scope
            .split_whitespace()
            .collect::<std::collections::BTreeSet<_>>()
            != expected_scope
                .split_whitespace()
                .collect::<std::collections::BTreeSet<_>>()
        || g.access_token.is_empty()
        || g.refresh_token.is_empty()
        || g.expires_in == 0
    {
        bail!("Unexpected token response. Sign in again.")
    }
    let device = match previous_device {
        Some(mut device) => {
            device.expires_at = g
                .device_expires_at
                .context("Missing refreshed device expiry")?;
            Some(device)
        }
        None => g.device,
    };
    Ok(Credentials {
        device,
        scope: g.scope,
        access_token: g.access_token,
        refresh_token: g.refresh_token,
        expires_at: now()?.saturating_add(g.expires_in),
    })
}
fn identity(client: &Client, issuer: &str, creds: &Credentials) -> Result<Identity> {
    checked(
        client
            .get(format!("{issuer}/oauth/cli/session"))
            .bearer_auth(&creds.access_token)
            .send(),
        "Account lookup",
    )?
    .json()
    .context("Invalid identity response")
}
fn nonce() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

enum Callback {
    Code(String),
    Denied,
    Invalid,
}
fn callback(target: &str, host: Option<&str>, expected_host: &str, state: &str) -> Callback {
    let Some((path, query)) = target.split_once('?') else {
        return Callback::Invalid;
    };
    if path != "/oauth/callback" || host != Some(expected_host) {
        return Callback::Invalid;
    }
    let mut fields = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if fields.insert(key, value).is_some() {
            return Callback::Invalid;
        }
    }
    if fields.get("state").map(|x| x.as_ref()) != Some(state)
        || fields.get("iss").map(|x| x.as_ref()) != Some(ISSUER)
    {
        return Callback::Invalid;
    }
    match (fields.get("code"), fields.get("error")) {
        (Some(code), None) if !code.is_empty() => Callback::Code(code.to_string()),
        (None, Some(_)) => Callback::Denied,
        _ => Callback::Invalid,
    }
}
fn browser_grant(
    client: &Client,
    issuer: &str,
    scope: &str,
    wait: Duration,
    installation: &str,
    previous: Option<&Device>,
    launch: impl FnOnce(&Url) -> Result<()>,
) -> Result<Credentials> {
    let server = Server::http("127.0.0.1:0")
        .map_err(|_| anyhow!("Cannot open the local sign-in callback."))?;
    let host = server.server_addr().to_string();
    let redirect = format!("http://{host}/oauth/callback");
    let state = nonce();
    let verifier = nonce();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let mut url = Url::parse("https://fish.audio/oauth/authorize")?;
    url.query_pairs_mut().extend_pairs([
        ("client_id", CLIENT_ID),
        ("scope", scope),
        ("cli_device_id", installation),
        ("resource", ISSUER),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("state", &state),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
    ]);
    eprintln!("Open this URL to authorize Fish Audio CLI:\n{url}");
    launch(&url)?;
    eprintln!("Choose a team and approve Fish Audio CLI in your browser.");
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = || {
            failure(
                "login_timeout",
                5,
                "Sign-in timed out. Run 'fa auth login' again.",
            )
        };
        if remaining.is_zero() {
            return Err(timeout());
        }
        let req = server.recv_timeout(remaining)?.ok_or_else(timeout)?;
        let host_header = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("Host"))
            .map(|h| h.value.as_str());
        let outcome = if req.method() == &Method::Get {
            callback(req.url(), host_header, &host, &state)
        } else {
            Callback::Invalid
        };
        let valid = !matches!(outcome, Callback::Invalid);
        let message = if valid {
            "Return to your terminal to see the result."
        } else {
            "Unrecognized callback."
        };
        let mut response = tiny_http::Response::from_string(message).with_status_code(if valid {
            200
        } else {
            400
        });
        for (k, v) in [
            ("Cache-Control", "no-store"),
            ("Referrer-Policy", "no-referrer"),
        ] {
            response.add_header(Header::from_bytes(k, v).expect("static header"));
        }
        let _ = req.respond(response);
        match outcome {
            Callback::Invalid => continue,
            Callback::Denied => {
                return Err(failure(
                    "authorization_denied",
                    3,
                    "Authorization was declined.",
                ));
            }
            Callback::Code(code) => {
                let mut params = vec![
                    ("grant_type", "authorization_code"),
                    ("client_id", CLIENT_ID),
                    ("redirect_uri", redirect.as_str()),
                    ("code_verifier", verifier.as_str()),
                    ("code", code.as_str()),
                ];
                let proof = previous.and_then(|d| d.api_key.as_deref()).map(|key| {
                    let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
                    format!(
                        "{:x}",
                        Sha256::digest(format!("{verifier}:{hash}").as_bytes())
                    )
                });
                if let Some(proof) = &proof {
                    params.push(("device_proof", proof));
                }
                return exchange(client, issuer, scope, None, &params);
            }
        }
    }
}

fn current_credentials(client: &Client, issuer: &str, dir: &Path) -> Result<Credentials> {
    let session = Session::open(dir)?;
    let mut creds = session.read()?.ok_or_else(login_required)?;
    if creds.expires_at <= now()?.saturating_add(60) {
        let device = creds.device.take();
        creds = exchange(
            client,
            issuer,
            &creds.scope,
            device,
            &[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", &creds.refresh_token),
            ],
        )?;
        session.save(&creds)?;
    }
    Ok(creds)
}

pub(crate) fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("FISHAUDIO_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(dirs::home_dir()
        .context("Cannot locate home directory")?
        .join(".fishaudio"))
}

pub(crate) fn has_env_api_key() -> bool {
    std::env::var("FISH_API_KEY")
        .ok()
        .is_some_and(|key| !key.trim().is_empty())
}

pub(crate) fn can_fallback_to_env_api_key() -> Result<bool> {
    if !has_env_api_key() {
        return Ok(false);
    }
    Ok(Session::open(&data_dir()?)?.read()?.is_none())
}

fn allows(granted: &str, required: &str, legacy: Option<&str>) -> bool {
    granted
        .split_whitespace()
        .any(|scope| scope == USE || scope == required || Some(scope) == legacy)
}

pub(crate) fn access(client: &Client, required: &str, legacy: Option<&str>) -> Result<String> {
    let creds = current_credentials(client, ISSUER, &data_dir()?)?;
    if !allows(&creds.scope, required, legacy) {
        return Err(failure(
            "consent_required",
            3,
            "Run 'fa auth login' and approve the requested team permissions.",
        ));
    }
    Ok(creds.access_token)
}

fn validate_device(
    creds: &mut Credentials,
    team_id: &str,
    previous: Option<&Device>,
) -> Result<()> {
    let device = creds.device.as_mut().context("The authorization page did not approve a device key. Run 'fa auth login' with the current authorization page.")?;
    anyhow::ensure!(
        device.team_id == team_id,
        "The device key belongs to a different team. Sign in again."
    );
    match device.mode.as_str() {
        "reuse" => {
            device.api_key = previous
                .filter(|d| d.team_id == device.team_id && d.key_id == device.key_id)
                .and_then(|d| d.api_key.clone());
        }
        "issued" | "oauth_only" => (),
        _ => bail!("Unexpected device authorization response."),
    }
    if device.mode != "oauth_only" {
        anyhow::ensure!(
            device.key_id.is_some()
                && device
                    .api_key
                    .as_ref()
                    .is_some_and(|k| k.starts_with("sk-fish-"))
                && !device.scopes.is_empty(),
            "Incomplete device key. Sign in again."
        );
    }
    anyhow::ensure!(
        !device.revocation_token.is_empty() && device.expires_at > now()?,
        "Invalid device authorization lifetime. Sign in again."
    );
    if device.mode == "oauth_only" {
        anyhow::ensure!(
            device.key_id.is_none() && device.api_key.is_none() && device.scopes.is_empty(),
            "Unexpected billing-role device key."
        );
    }
    Ok(())
}

pub(super) fn execute(action: Auth) -> Result<Output> {
    match action {
        Auth::Token {
            action: crate::TokenCommand::Mint(args),
        } => args.execute(),
        Auth::RevokeExposed(args) => args.execute(),
        Auth::KeyInfo { device, .. } => crate::production::key_info(device),
        Auth::Login { read_only } => {
            if !io::stdin().is_terminal() && !io::stderr().is_terminal() {
                return Err(failure(
                    "interactive_login_required",
                    3,
                    "Browser sign-in requires an interactive terminal. In CI or headless environments, set FISH_API_KEY instead.",
                ));
            }
            let scope = if read_only { READ } else { USE };
            let client = http()?;
            let dir = data_dir()?;
            let session = Session::open(&dir)?;
            let old = session.read()?;
            let previous = old.as_ref().and_then(|c| c.device.as_ref());
            let id = session.installation_id()?;
            let mut creds = browser_grant(
                &client,
                ISSUER,
                scope,
                Duration::from_secs(300),
                &id,
                previous,
                |url| {
                    if let Err(err) = open::that_detached(url.as_str()) {
                        eprintln!(
                            "Could not open your browser automatically ({err}). Open the URL above manually."
                        );
                    }
                    Ok(())
                },
            )?;
            let saved = (|| -> Result<Identity> {
                let identity = identity(&client, ISSUER, &creds)?;
                validate_device(&mut creds, &identity.team_id, previous)?;
                session.save(&creds)?;
                Ok(identity)
            })();
            let result = match saved {
                Ok(identity) => identity,
                Err(error) => {
                    if let Some(device) = creds.device.as_ref() {
                        retire_device(&client, &session, device)?;
                    }
                    return Err(error);
                }
            };
            if let (Some(prior), Some(current)) = (previous, creds.device.as_ref())
                && prior.revocation_token != current.revocation_token
                && (prior.key_id != current.key_id || prior.key_id.is_none())
            {
                retire_device(&client, &session, prior)?;
            }
            Ok(result.output(creds.device.as_ref()))
        }
        Auth::Status => {
            let client = http()?;
            let creds = current_credentials(&client, ISSUER, &data_dir()?)?;
            Ok(identity(&client, ISSUER, &creds)?.output(creds.device.as_ref()))
        }
        Auth::Logout => {
            let dir = data_dir()?;
            let session = Session::open(&dir)?;
            match session.read() {
                Ok(Some(creds)) if creds.device.is_some() => {
                    let device = creds.device.as_ref().expect("device session");
                    if revoke_device(&http()?, device).is_err() {
                        session.record_pending_revocation(device)?;
                        session.remove()?;
                        return Err(failure(
                            "revocation_unconfirmed",
                            5,
                            &format!(
                                "Local credentials removed. Online revocation is unconfirmed. Check {} and revoke the listed key in the team's API Keys page.",
                                dir.join("pending-revocations.json").display()
                            ),
                        ));
                    }
                }
                Err(_) => eprintln!(
                    "Local credentials are unreadable. Check the team's API Keys page for a device key to revoke."
                ),
                _ => (),
            }
            session.remove()?;
            Ok(Output::new(
                json!({"signed_in":false}),
                "Signed out on this device.".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests;

// A dropped connection or a server failure after dispatch can follow a committed write.
pub(crate) fn send_once(
    request: reqwest::blocking::RequestBuilder,
    step: &str,
    recovery: &str,
) -> Result<Response> {
    send_once_with_timeout(request, step, recovery, Duration::from_secs(180))
}
pub(crate) fn send_once_with_timeout(
    request: reqwest::blocking::RequestBuilder,
    step: &str,
    recovery: &str,
    timeout: Duration,
) -> Result<Response> {
    let response = request.timeout(timeout).send();
    match response {
        Err(_) => Err(failure_with_meta(
            "outcome_unconfirmed",
            1,
            format!("{step}: outcome unknown. {recovery}"),
            None,
            None,
            None,
        )),
        Ok(res)
            if res.status().is_server_error()
                || res.status() == reqwest::StatusCode::REQUEST_TIMEOUT =>
        {
            let status = res.status();
            let (meta, body) = error_response(res);
            let mut message = format!("{step}: outcome unknown (HTTP {status}).");
            if let Some(detail) = extract_body_detail(&body) {
                append_sentence(&mut message, &detail);
            }
            if let Some(retry_after) = &meta.retry_after {
                append_sentence(&mut message, &format!("Retry-After: {retry_after}"));
            }
            append_sentence(&mut message, recovery);
            if let Some(id) = &meta.request_id {
                append_sentence(&mut message, &format!("Request ID {id}"));
            }
            Err(meta.failure(
                "outcome_unconfirmed",
                1,
                message,
                status.as_u16(),
                Vec::new(),
            ))
        }
        Ok(res) => check_status(res, step),
    }
}

fn retire_device(client: &Client, session: &Session, device: &Device) -> Result<()> {
    if revoke_device(client, device).is_err() {
        session.record_pending_revocation(device)?;
        eprintln!(
            "Device revocation is unconfirmed. Review the team and key IDs in ~/.fishaudio/pending-revocations.json."
        );
    }
    Ok(())
}

fn revoke_device(client: &Client, device: &Device) -> Result<()> {
    checked(
        client
            .post(format!("{ISSUER}/oauth/cli/device/logout"))
            .json(&json!({"revocation_token":device.revocation_token}))
            .send(),
        "Revoke device",
    )?;
    Ok(())
}

pub(crate) fn wallet_key() -> Result<Option<(String, Option<String>)>> {
    let creds = Session::open(&data_dir()?)?.read()?;
    let Some(creds) = creds else {
        if has_env_api_key() {
            return Ok(Some((crate::production::api_key()?, None)));
        }
        return Ok(None);
    };
    match creds.device {
        None => Ok(None),
        Some(d) if d.mode == "oauth_only" => Ok(None),
        Some(d) if d.scopes.iter().any(|s| s == "billing:read") => Ok(Some((
            d.api_key.ok_or_else(invalid_credentials)?,
            Some(d.team_id),
        ))),
        Some(_) => Err(failure(
            "scope_required",
            3,
            "The device key requires billing:read to view the team wallet.",
        )),
    }
}

pub(crate) fn device_key(required: &str) -> Result<String> {
    let creds = Session::open(&data_dir()?)?
        .read()?
        .ok_or_else(login_required)?;
    validate_device_key(creds, required).map(|(key, _)| key)
}

fn validate_device_key(creds: Credentials, required: &str) -> Result<(String, String)> {
    let device = creds.device.ok_or_else(|| failure("device_login_required", 3,
        "Run 'fa auth login' once to authorize a device API key, or use --use-api-key with FISH_API_KEY."))?;
    if device.expires_at <= now()? {
        return Err(failure(
            "device_login_required",
            3,
            "The device authorization expired. Run 'fa auth login'.",
        ));
    }
    if !required.is_empty()
        && !required
            .split('|')
            .any(|wanted| device.scopes.iter().any(|s| s == wanted))
    {
        return Err(failure(
            "scope_required",
            3,
            &format!(
                "Required device API key permission: {required}. Check the selected team's role and sign-in permissions, or use --use-api-key with a suitably scoped FISH_API_KEY."
            ),
        ));
    }
    let key = device.api_key.ok_or_else(|| {
        failure(
            "device_key_unavailable",
            3,
            "This team role has no device API key. Check 'fa team current'.",
        )
    })?;
    Ok((key, device.team_id))
}

pub(crate) fn business_identity(
    use_api_key: bool,
    required: &str,
) -> Result<(String, Option<String>)> {
    if use_api_key {
        return Ok((crate::production::api_key()?, None));
    }
    let creds = Session::open(&data_dir()?)?.read()?;
    match creds {
        None if has_env_api_key() => Ok((crate::production::api_key()?, None)),
        None => Err(login_required()),
        Some(creds) => {
            let (key, team_id) = validate_device_key(creds, required)?;
            Ok((key, Some(team_id)))
        }
    }
}

pub(crate) fn business_key(use_api_key: bool, required: &str) -> Result<String> {
    business_identity(use_api_key, required).map(|(key, _)| key)
}
