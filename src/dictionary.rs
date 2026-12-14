use crate::{Failure, Output, auth, failure, parse_id, production, terminal};
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use reqwest::{Method, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufReader},
    path::PathBuf,
    str::FromStr,
};

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DictionaryRef {
    id: String,
    version: String,
}

impl FromStr for DictionaryRef {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (id, version) = value
            .split_once(':')
            .ok_or("use DICTIONARY_ID:VERSION_ID")?;
        Ok(Self {
            id: parse_id(id)?,
            version: parse_id(version)?,
        })
    }
}

#[derive(Args)]
pub(crate) struct Dictionary {
    /// Use the team API key in FISH_API_KEY
    #[arg(long, global = true)]
    use_api_key: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// List dictionaries in the selected team
    List(Page),
    /// Create an empty team dictionary
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        description: Option<String>,
    },
    /// Read a dictionary and its latest version ID
    Get {
        #[arg(value_parser=parse_id)]
        id: String,
    },
    /// Edit the dictionary's name or description
    Update {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Archive a dictionary and hide it from the team's list
    Archive {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(long)]
        yes: bool,
    },
    /// Publish, inspect, compare and archive snapshots of the rules
    Version {
        #[command(subcommand)]
        action: Version,
    },
}

#[derive(Args)]
struct Page {
    /// Continue from next_cursor in a previous response
    #[arg(long, conflicts_with = "page")]
    cursor: Option<String>,
    /// One-based page number
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    page: Option<u32>,
    /// Number of results per page (1-100)
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..=100))]
    page_size: Option<u32>,
    /// Request a total count with cursor pagination
    #[arg(long)]
    include_total: bool,
}

impl Page {
    fn query(self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        if let Some(n) = self.page {
            query.push(("page", n.to_string()));
        }
        if let Some(n) = self.page_size {
            query.push(("page_size", n.to_string()));
        }
        if let Some(cursor) = self.cursor {
            query.push(("cursor", cursor));
        }
        if self.include_total {
            query.push(("include_total", "true".into()));
        }
        query
    }
}

#[derive(Subcommand)]
enum Version {
    /// List published versions, newest first
    List {
        #[arg(value_parser=parse_id)]
        id: String,
        #[command(flatten)]
        page: Page,
    },
    /// Read a version with its complete ordered rules
    Get {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(value_parser=parse_id)]
        version: String,
    },
    /// Publish a full snapshot; use --base for every publish after the first
    #[command(after_long_help = r#"Example rules.json:
  [{"key":"FA","value":"Fish Audio","type":"alias"}]

  fa dictionary version publish DICTIONARY_ID --rules rules.json
  fa dictionary version publish DICTIONARY_ID --base PREVIOUS_VERSION_ID --rules revised.json

Each file contains every rule to keep, in application order. Use [] to publish an empty version."#)]
    Publish {
        #[arg(value_parser=parse_id)]
        id: String,
        /// Full ordered JSON array of rules; use - to read stdin
        #[arg(long, value_name = "FILE")]
        rules: PathBuf,
        /// Latest version you edited. Omit only on the first publish
        #[arg(long,value_parser=parse_id)]
        base: Option<String>,
        /// Optional note for this version
        #[arg(long)]
        description: Option<String>,
    },
    /// Compare TARGET against BASE and show rule-level changes
    Compare {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(value_parser=parse_id)]
        target: String,
        #[arg(long,value_parser=parse_id)]
        base: String,
    },
    /// Archive a historical version
    Archive {
        #[arg(value_parser=parse_id)]
        id: String,
        #[arg(value_parser=parse_id)]
        version: String,
        #[arg(long)]
        yes: bool,
    },
}

fn invalid(message: &str) -> anyhow::Error {
    failure("invalid_input", 2, message)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    key: String,
    value: String,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    kind: Option<RuleType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    case_sensitive: Option<bool>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RuleType {
    Alias,
    Phoneme,
}

fn load_rules(path: PathBuf) -> Result<Vec<Rule>> {
    let rules: Vec<Rule> = if path.as_os_str() == "-" {
        serde_json::from_reader(io::stdin().lock())
    } else {
        let file = File::open(&path).map_err(|_| invalid("Cannot open the rules file."))?;
        serde_json::from_reader(BufReader::new(file))
    }
    .map_err(|e| {
        invalid(&format!(
            "Expected an ordered JSON array of rules with key and value: {e}"
        ))
    })?;
    if rules.len() > 5000
        || rules
            .iter()
            .any(|r| r.key.trim().is_empty() || r.value.trim().is_empty())
    {
        return Err(invalid(
            "Use at most 5000 rules with nonempty keys and values.",
        ));
    }
    Ok(rules)
}

const ROOT: &str = "/v1/pronunciation-dictionaries";
struct Operation {
    method: Method,
    path: String,
    query: Vec<(&'static str, String)>,
    body: Option<Value>,
}
impl Operation {
    fn new(method: Method, path: String) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
            body: None,
        }
    }
    fn list(path: String, page: Page) -> Self {
        Self {
            query: page.query(),
            ..Self::new(Method::GET, path)
        }
    }
    fn archive(path: String, yes: bool) -> Result<Self> {
        if !yes {
            return Err(invalid("Add --yes to confirm archiving this ID."));
        }
        Ok(Self::new(Method::DELETE, path))
    }
    fn write(method: Method, path: String, body: Value) -> Self {
        Self {
            body: Some(body),
            ..Self::new(method, path)
        }
    }
}

fn metadata(name: Option<String>, description: Option<String>) -> Result<Value> {
    let mut body = serde_json::Map::new();
    if let Some(n) = name {
        if n.trim().is_empty() || n.trim().chars().count() > 128 {
            return Err(invalid("Use a dictionary name of 1–128 characters."));
        }
        body.insert("name".into(), n.into());
    }
    if let Some(d) = description {
        body.insert("description".into(), d.into());
    }
    if body.is_empty() {
        return Err(invalid("Supply --name or --description."));
    }
    Ok(body.into())
}

impl Action {
    fn operation(self) -> Result<Operation> {
        let op = match self {
            Self::List(page) => Operation::list(ROOT.into(), page),
            Self::Get { id } => Operation::new(Method::GET, format!("{ROOT}/{id}")),
            Self::Create { name, description } => Operation::write(
                Method::POST,
                ROOT.into(),
                metadata(Some(name), description)?,
            ),
            Self::Update {
                id,
                name,
                description,
            } => Operation::write(
                Method::PATCH,
                format!("{ROOT}/{id}"),
                metadata(name, description)?,
            ),
            Self::Archive { id, yes } => return Operation::archive(format!("{ROOT}/{id}"), yes),
            Self::Version { action } => match action {
                Version::List { id, page } => {
                    Operation::list(format!("{ROOT}/{id}/versions"), page)
                }
                Version::Get { id, version } => {
                    Operation::new(Method::GET, format!("{ROOT}/{id}/versions/{version}"))
                }
                Version::Compare { id, target, base } => Operation {
                    query: vec![("base_version_id", base)],
                    ..Operation::new(
                        Method::GET,
                        format!("{ROOT}/{id}/versions/{target}/compare"),
                    )
                },
                Version::Publish {
                    id,
                    rules,
                    base,
                    description,
                } => Operation::write(
                    Method::POST,
                    format!("{ROOT}/{id}/versions"),
                    json!({"items":load_rules(rules)?,"expected_latest_version_id":base,"description":description.unwrap_or_default()}),
                ),
                Version::Archive { id, version, yes } => {
                    return Operation::archive(format!("{ROOT}/{id}/versions/{version}"), yes);
                }
            },
        };
        Ok(op)
    }
}

fn required<'a>(obj: &'a Value, field: &str) -> Result<&'a str> {
    obj.get(field)
        .and_then(Value::as_str)
        .context("Incomplete dictionary response.")
}

fn summary(obj: &Value) -> Result<String> {
    let id = required(obj, "id")?;
    anyhow::ensure!(crate::valid_id(id), "Invalid ID in dictionary response.");
    if let Some(name) = obj["name"].as_str() {
        Ok(format!("{id}  {}", terminal::one_line(name)))
    } else {
        let n = obj["version_number"]
            .as_u64()
            .map_or_else(|| "version".to_owned(), |n| format!("v{n}"));
        Ok(format!(
            "{id}  {n}  {} rules",
            obj["item_count"].as_u64().context("Missing rule count.")?
        ))
    }
}

fn rule_label(row: &Value, previous: bool) -> Result<String> {
    let (key, value, kind, case) = if previous {
        ("base_key", "base_value", "base_type", "base_case_sensitive")
    } else {
        ("key", "value", "type", "case_sensitive")
    };
    let sensitivity = if row[case] == true {
        ", case-sensitive"
    } else {
        ""
    };
    Ok(format!(
        "{} → {} ({}{sensitivity})",
        terminal::one_line(required(row, key)?),
        terminal::one_line(required(row, value)?),
        terminal::one_line(required(row, kind)?),
    ))
}

fn render(data: &Value) -> Result<String> {
    let mut lines = Vec::new();
    if let Some(rows) = data["dictionaries"]
        .as_array()
        .or_else(|| data["versions"].as_array())
    {
        for row in rows {
            lines.push(summary(row)?);
        }
        if lines.is_empty() {
            lines.push("No results.".into());
        }
        if let Some(cursor) = data["next_cursor"].as_str() {
            lines.push(format!("Next cursor: {}", terminal::one_line(cursor)));
        }
        if let Some(total) = data["total"].as_u64() {
            lines.push(format!("Total: {total}"));
        }
    } else if let Some(rows) = data["rows"].as_array() {
        lines.push(format!(
            "Added {} · Changed {} · Removed {}",
            data["added"], data["changed"], data["removed"]
        ));
        for row in rows {
            let status = required(row, "status")?;
            let target = rule_label(row, false)?;
            let detail = match status {
                "changed" => format!("{}  ⇒  {target}", rule_label(row, true)?),
                "moved" => format!("{target}  [index {} → {}]", row["base_order"], row["order"]),
                _ => target,
            };
            lines.push(format!("{}  {detail}", terminal::one_line(status)));
        }
    } else {
        lines.push(summary(data)?);
        if let Some(desc) = data["description"].as_str().filter(|s| !s.is_empty()) {
            lines.push(terminal::one_line(desc));
        }
        if let Some(version) = data["latest_version_id"].as_str() {
            lines.push(format!("Latest version: {}", terminal::one_line(version)));
        }
        if let Some(items) = data["items"].as_array() {
            for rule in items {
                lines.push(rule_label(rule, false)?);
            }
        }
    }
    Ok(lines.join("\n"))
}

pub(crate) fn execute(args: Dictionary, json_mode: bool) -> Result<Output> {
    let op = args.action.operation()?;
    let client = auth::http()?;
    let write = op.method != Method::GET;
    let token = if args.use_api_key {
        production::api_key()?
    } else {
        auth::business_key(
            false,
            if write {
                "models:write"
            } else {
                "models:read|tts:write"
            },
        )?
    };
    let _loading = terminal::loading("Contacting the dictionary service", json_mode);
    send(&client, auth::ISSUER, &token, op)
}

fn send(client: &Client, issuer: &str, token: &str, op: Operation) -> Result<Output> {
    let mut request = client
        .request(op.method.clone(), format!("{issuer}{}", op.path))
        .bearer_auth(token)
        .query(&op.query);
    if let Some(body) = op.body {
        request = request.json(&body);
    }
    let step = "Pronunciation dictionary";
    let response = if op.method == Method::GET {
        auth::checked(request.send(), step)
    } else {
        auth::send_once(
            request,
            step,
            "Inspect the dictionary or its versions before retrying.",
        )
    };
    let response = response.map_err(|err| {
        let Some(prev) = err.downcast_ref::<Failure>() else {
            return err;
        };
        let status = prev.3;
        let request_id = prev.4.clone();
        let upstream_code = prev.5.clone();
        let (code, base) = match status {
            Some(409) if op.method == Method::POST => (
                "dictionary_conflict",
                "The dictionary changed or is archived. Check the latest version and review your rules before publishing again.",
            ),
            Some(409) => (
                "dictionary_conflict",
                "Check the dictionary and version state. Only an active historical version can be archived.",
            ),
            Some(404) => ("dictionary_not_found", "Dictionary or version not found in this team."),
            Some(422) => (
                "invalid_dictionary",
                "The service rejected these fields. Check the name, rule lengths and duplicate keys.",
            ),
            _ => return err,
        };
        let mut message = base.to_owned();
        if let Some(detail) = prev
            .2
            .split_once("HTTP ")
            .and_then(|(_, rest)| rest.split_once(". "))
            .map(|(_, extra)| extra.trim())
            .filter(|s| !s.is_empty())
        {
            message.push(' ');
            message.push_str(detail);
        }
        crate::failure_with_meta(code, 1, message, status, request_id, upstream_code)
    })?;
    if op.method == Method::DELETE {
        if response.status() != reqwest::StatusCode::NO_CONTENT {
            bail!("Unexpected archive response. Check the resource before retrying.");
        }
        let id = op.path.rsplit('/').next().unwrap_or_default();
        return Ok(Output::new(
            json!({"id":id,"status":"archived"}),
            format!("Archived {id}"),
        ));
    }
    let data: Value = response.json().context(
        "Incomplete dictionary response. For a write, check the resource before retrying.",
    )?;
    let human = render(&data)?;
    Ok(Output::new(data, human))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, Command};
    use clap::Parser;
    use std::{fs, thread, time::Duration};
    use tiny_http::{Response, Server};

    const ID: &str = "00000000000000000000000000000001";
    const BASE: &str = "00000000000000000000000000000002";

    fn operation(args: &[&str]) -> Result<Operation> {
        let cmd =
            Cli::try_parse_from(["fa", "dictionary"].into_iter().chain(args.iter().copied()))?;
        let Command::Dictionary(args) = cmd.command else {
            unreachable!()
        };
        args.action.operation()
    }

    #[test]
    fn publishing_preserves_snapshot_and_base_and_surfaces_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let rules = dir.path().join("rules.json");
        let items = json!([{"type":"alias","key":"FA","value":"Fish Audio","case_sensitive":true},
                         {"key":"fish","value":"fɪʃ"}]);
        fs::write(&rules, items.to_string()).unwrap();
        let op = operation(&[
            "version",
            "publish",
            ID,
            "--base",
            BASE,
            "--rules",
            rules.to_str().unwrap(),
        ])
        .unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut r = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            assert_eq!(r.method().as_str(), "POST");
            assert_eq!(r.url(), format!("{ROOT}/{ID}/versions"));
            assert_eq!(
                serde_json::from_reader::<_, Value>(r.as_reader()).unwrap(),
                json!({"items":items,"expected_latest_version_id":BASE,"description":""})
            );
            r.respond(Response::empty(409)).unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let err = send(&client, &url, "test-key", op).err().unwrap();
        assert_eq!(
            err.downcast_ref::<Failure>().unwrap().0,
            "dictionary_conflict"
        );
        worker.join().unwrap();
    }

    #[test]
    fn shows_case_only_rule_change_in_terminal_diff() {
        let diff = json!({"added":0,"removed":0,"changed":1,"rows":[{
            "key":"FA","value":"Fish","type":"alias","case_sensitive":true,"status":"changed",
            "base_key":"FA","base_value":"Fish","base_type":"alias","base_case_sensitive":false
        }]});
        let human = render(&diff).unwrap();
        assert!(human.contains("FA → Fish (alias)  ⇒  FA → Fish (alias, case-sensitive)"));
    }

    #[test]
    fn validates_ids_pagination_and_archive_selection_before_auth() {
        for args in [
            &["get", "invalid"][..],
            &["archive", ID],
            &["version", "archive", ID, BASE],
            &["list", "--page", "1", "--cursor", "c"],
            &["update", ID],
        ] {
            assert!(operation(args).is_err());
        }
        assert_eq!(
            operation(&["version", "compare", ID, BASE, "--base", ID])
                .unwrap()
                .query,
            vec![("base_version_id", ID.into())]
        );
        assert_eq!(
            operation(&[
                "version",
                "list",
                ID,
                "--cursor",
                "a+b/c",
                "--page-size",
                "2"
            ])
            .unwrap()
            .query,
            vec![("page_size", "2".into()), ("cursor", "a+b/c".into())]
        );
        assert!(operation(&["archive", ID, "--yes"]).is_ok());
        assert!("abc:xyz".parse::<DictionaryRef>().is_err());
    }
}
