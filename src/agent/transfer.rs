//! A transfer creates a draft. Unlike a project, it never edits an existing config.
use super::*;
use crate::terminal::one_line;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

const HELP: &str = "1. With the source credential: fa agent export ID --live -o transfer.json
2. Set FISH_API_KEY to the destination key (agents:read and agents:write).
3. fa agent import transfer.json --dry-run --use-api-key --json
4. Save map_template separately, replace nulls with destination values, then repeat with --map map.json.
5. When ready is true, confirm both IDs, for example:
   fa agent import transfer.json --use-api-key --map map.json --confirm-team TEAM_ID --confirm-workspace WORKSPACE_ID
   Omit --map if there are no dependencies. Resource mappings take IDs. Map each additional library voice at /voice/additional_voices/{index}/voice_id in the listed order. Built-in Live 3 names carry over without mapping. Private settings take replacement JSON in the create format. Supply new signing secrets at required_secrets paths.

Keep files private. Review prompts and mappings before use. Tests and phone links reflect current assignments. Use \"manual\" for phone and integration entries, then reconnect in the destination before testing. Import never publishes, moves numbers or copies credentials.

If the connection drops or verification fails, the draft may already exist. Run import --dry-run with the same transfer file, destination and mappings. Check the draft before resuming. A new export has a different import ID and can create a second draft.";

pub(super) fn commands(root: Command) -> Command {
    root.subcommand(
        Command::new("export")
            .about("Save a private transfer file for another team or workspace")
            .arg(pos("agent_id"))
            .arg(flag("live").help("Copy the currently published version"))
            .arg(flag("draft").help("Copy the unpublished configuration"))
            .group(
                clap::ArgGroup::new("source")
                    .args(["live", "draft"])
                    .required(true),
            )
            .arg(
                arg("output")
                    .short('o')
                    .required(true)
                    .help("New JSON file; existing files are never replaced"),
            )
            .after_help(HELP),
    )
    .subcommand(
        Command::new("import")
            .about("Check dependencies or create an unpublished draft in the destination")
            .arg(pos("file").help("Unmodified JSON written by agent export"))
            .arg(arg("map").help("Private JSON object keyed by the paths in map_template"))
            .arg(
                flag("dry-run")
                    .conflicts_with_all(["confirm-team", "confirm-workspace"])
                    .help("Read only. Exit 1 for blockers; the report stays on stdout"),
            )
            .arg(
                arg("confirm-team")
                    .required_unless_present("dry-run")
                    .help("Destination team_id from the dry run"),
            )
            .arg(
                arg("confirm-workspace")
                    .required_unless_present("dry-run")
                    .help("Destination workspace_id from the same dry run"),
            )
            .after_help(HELP),
    )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    format: u8,
    import_id: String,
    source: Value,
    body: Value,
    dependencies: BTreeMap<String, Dependency>,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Dependency {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    required_secrets: Vec<String>,
}
type Deps = BTreeMap<String, Dependency>;

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn linked(api: &Api, id: &str, resource: &str, field: &str) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut cursor = None::<String>;
    loop {
        let mut req = api
            .request("GET", &[resource])?
            .query(&[("agent_id", id), ("page_size", "100")]);
        if let Some(c) = &cursor {
            req = req.query(&[("cursor", c)]);
        }
        let page = decode(api.send("GET", req)?)?;
        for item in page[resource.replace('-', "_")]
            .as_array()
            .context("Invalid resource list")?
        {
            ids.insert(string(item, field)?.to_owned());
        }
        if !page["has_more"].as_bool().context("Missing pagination")? {
            return Ok(ids);
        }
        let c = string(&page, "next_cursor")?.to_owned();
        ensure!(seen.insert(c.clone()), "Repeated resource cursor");
        cursor = Some(c);
    }
}

fn record(deps: &mut Deps, path: &str, kind: &str, id: Option<&str>) {
    deps.insert(
        path.into(),
        Dependency {
            kind: kind.into(),
            source_id: id.map(str::to_owned),
            required_secrets: Vec::new(),
        },
    );
}

// Replace the entire section, including URLs, headers and provider-specific values.
// User text remains private to the file and must be reviewed by its owner.
fn section(path: &str) -> Option<&'static str> {
    match path {
        "/llm/custom" | "/llm/fallback" => Some("llm"),
        "/webhooks/post_call" | "/webhooks/conversation_init" => Some("webhook"),
        "/conversation/transfer_destinations" => Some("destinations"),
        "/variables/defaults" => Some("variables"),
        _ => None,
    }
}
fn is_voice_path(path: &str) -> bool {
    matches!(path, "/voice/voice_id" | "/prompt/disclosure/voice_id")
        || path
            .strip_prefix("/voice/additional_voices/")
            .and_then(|s| s.strip_suffix("/voice_id"))
            .is_some_and(|index| index.parse::<usize>().is_ok())
}

fn project(v: &Value, schema: &Value, root: &Value, path: &str, deps: &mut Deps) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    if let Some(kind) = section(path)
        && !v.as_array().is_some_and(Vec::is_empty)
        && !v.as_object().is_some_and(serde_json::Map::is_empty)
        && (path != "/llm/fallback"
            || v["models"]
                .as_array()
                .is_some_and(|models| models.iter().any(|x| !x["custom"].is_null())))
    {
        record(deps, path, kind, None);
        if kind == "webhook" {
            let mut secrets = Vec::new();
            if v["has_secret"] == true {
                secrets.push("/secret".to_owned());
            }
            if let Some(hooks) = v.as_array() {
                for (i, h) in hooks.iter().enumerate() {
                    if h["has_secret"] == true {
                        secrets.push(format!("/{i}/secret"))
                    }
                }
            }
            deps.get_mut(path).unwrap().required_secrets = secrets;
        }
        return Ok(Value::Null);
    }
    let schema = schema["anyOf"]
        .as_array()
        .and_then(|xs| xs.iter().find(|s| s["type"] != "null"))
        .unwrap_or(schema);
    let schema = if let Some(r) = schema["$ref"].as_str() {
        root.pointer(r.trim_start_matches('#'))
            .context("Invalid config schema")?
    } else {
        schema
    };
    if let Some(obj) = v.as_object() {
        let mut out = json!({});
        for (k, item) in obj {
            let p = format!("{path}/{k}");
            if k.contains(['/', '~']) {
                return Err(input("Unexpected configuration key"));
            }
            if p == "/tools/integrations" {
                for (i, link) in item
                    .as_array()
                    .context("Invalid integrations")?
                    .iter()
                    .enumerate()
                {
                    record(
                        deps,
                        &format!("/integrations/{i}"),
                        "integration",
                        Some(string(link, "provider_key")?),
                    );
                }
                continue;
            }
            if let Some(sub) = schema["properties"].get(k) {
                out[k] = project(item, sub, root, &p, deps)?;
            } else if !matches!(
                p.as_str(),
                "/agent_id"
                    | "/config_hash"
                    | "/updated_at"
                    | "/knowledge_base/knowledge_sources"
                    | "/voice/asr_model"
                    | "/voice/live3_voice"
                    | "/voice/keyterms"
                    | "/voice/multilingual_asr"
                    | "/conversation/reengage_enabled"
            ) && !item.is_null()
            {
                return Err(input(
                    "Unrecognized configuration field. Update the CLI before retrying.",
                ));
            }
        }
        return Ok(out);
    }
    if let Some(items) = v.as_array() {
        return items
            .iter()
            .enumerate()
            .map(|(i, x)| project(x, &schema["items"], root, &format!("{path}/{i}"), deps))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array);
    }
    if let Some(id) = v.as_str().filter(|s| !s.is_empty()) {
        let kind = match path {
            _ if is_voice_path(path)
                && !matches!(
                    id,
                    "clara"
                        | "nora"
                        | "owen"
                        | "marco"
                        | "milo"
                        | "jonah"
                        | "harper"
                        | "patricia"
                        | "maddie"
                        | "ethan"
                        | "tyler"
                        | "brianna"
                ) =>
            {
                Some("voice")
            }
            "/voice/background_sound/custom_asset_id" => Some("background"),
            "/prompt/disclosure/audio_asset_id" => Some("disclosure"),
            _ if path.starts_with("/tools/tool_ids/")
                || path.starts_with("/tools/after_call_tool_ids/") =>
            {
                Some("tool")
            }
            _ if path.starts_with("/knowledge_base/knowledge_source_ids/") => Some("knowledge"),
            _ if path.starts_with("/voice/pronunciation_dictionary_ids/") => Some("dictionary"),
            _ => None,
        };
        if let Some(kind) = kind {
            record(deps, path, kind, Some(id))
        }
    }
    Ok(v.clone())
}
fn writable(config: &Value, deps: &mut Deps) -> Result<Value> {
    let root: Value = serde_json::from_str(include_str!("../../data/schemas.json"))?;
    ensure!(config.is_object(), "Missing Agent configuration");
    project(
        config,
        &root["components"]["schemas"]["PublicAgentConfigPatchPayload"],
        &root,
        "",
        deps,
    )
}

fn export(api: &Api, m: &ArgMatches) -> Result<Output> {
    let dest = Path::new(required(m, "output"));
    if dest.try_exists()? {
        return Err(input("Choose a new transfer filename."));
    }
    let id = required(m, "agent_id");
    let team = api.team()?;
    let agent = api.call("GET", &["agents", id], None)?;
    ensure!(agent["agent_id"] == id, "Unexpected source Agent");
    let live = m.get_flag("live");
    let (config, version) = if live {
        let v = versions::live(api, id)?;
        (v["config"].clone(), v["version_number"].clone())
    } else {
        (
            api.call("GET", &["agents", id, "config"], None)?,
            Value::Null,
        )
    };
    ensure!(config["agent_id"] == id, "Unexpected source config");
    let mut deps = Deps::new();
    let safe = writable(&config, &mut deps)?;
    for (list, field, kind) in [
        ("tests", "test_id", "test"),
        ("phone-numbers", "phone_number_id", "phone"),
    ] {
        for (i, ref_id) in linked(api, id, list, field)?.iter().enumerate() {
            record(&mut deps, &format!("/{list}/{i}"), kind, Some(ref_id))
        }
    }
    let source = json!({
        "agent_id":id,"team_id":team,"workspace_id":string(&agent,"workspace_id")?,
        "version_number":version,"kind":if live{"live"}else{"draft"},"config_hash":config["config_hash"]
    });
    let body = json!({"name":string(&agent,"name")?,"description":agent["description"].as_str().unwrap_or_default(),"config":safe});
    let transfer = Transfer {
        format: 1,
        import_id: format!("{:032x}", rand::random::<u128>()),
        source,
        body,
        dependencies: deps,
    };
    let encoded = serde_json::to_string(&transfer)?;
    let lower = encoded.to_ascii_lowercase();
    if ["sk-fish-", "ek-fish-", "bearer ", "-----begin private key"]
        .iter()
        .any(|s| lower.contains(s))
    {
        return Err(input(
            "Possible credential in Agent content. Remove it before export.",
        ));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dest.parent().context("Invalid output path")?)?;
    serde_json::to_writer_pretty(
        &mut tmp,
        &json!({"transfer":transfer,"sha256":digest(encoded)}),
    )?;
    writeln!(tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dest).map_err(|e| e.error)?;
    Ok(Output::new(
        json!({"output":dest,"source":transfer.source,"dependencies":transfer.dependencies}),
        format!(
            "Saved {} ({} dependencies). Review private content before sharing.",
            one_line(&dest.display().to_string()),
            transfer.dependencies.len()
        ),
    ))
}

fn load(path: &str) -> Result<Value> {
    let bytes = fs::read(path).context("Cannot read transfer or map file")?;
    serde_json::from_slice(&bytes).map_err(|_| input("Invalid transfer or map JSON."))
}
fn read_bundle(path: &str) -> Result<Transfer> {
    let raw = load(path)?;
    let t: Transfer = serde_json::from_value(raw["transfer"].clone())
        .map_err(|_| input("Invalid transfer format."))?;
    ensure!(
        t.format == 1
            && t.import_id.len() == 32
            && t.import_id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && raw["sha256"] == digest(serde_json::to_vec(&t)?),
        "Invalid transfer checksum or version. Export again."
    );
    let mut expected = Deps::new();
    let filtered = writable(&t.body["config"], &mut expected)?;
    ensure!(
        t.body
            == json!({"name":string(&t.body,"name")?,"description":t.body["description"].as_str().context("Missing description")?,"config":filtered}),
        "Unexpected fields in transfer"
    );
    for (p, d) in &t.dependencies {
        if expected.get(p) == Some(d) {
            continue;
        }
        let external = match d.kind.as_str() {
            "test" => Some("/tests/"),
            "phone" => Some("/phone-numbers/"),
            "integration" => Some("/integrations/"),
            _ => None,
        };
        ensure!(
            external
                .and_then(|prefix| p.strip_prefix(prefix))
                .and_then(|i| i.parse::<usize>().ok())
                .is_some()
                || (section(p) == Some(&d.kind)
                    && t.body["config"].pointer(p) == Some(&Value::Null)),
            "Invalid dependency path"
        );
    }
    ensure!(
        expected.keys().all(|p| t.dependencies.contains_key(p)),
        "Incomplete dependency list"
    );
    Ok(t)
}

fn verify_id(api: &Api, kind: &str, id: &str, workspace: &str) -> Result<bool> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Ok(false);
    }
    let (route, key) = match kind {
        "tool" => ("tools", "tool_id"),
        "knowledge" => ("knowledge-sources", "knowledge_source_id"),
        "test" => ("tests", "test_id"),
        "voice" | "dictionary" => {
            let (prefix, key) = if kind == "voice" {
                ("model/", "_id")
            } else {
                ("v1/pronunciation-dictionaries/", "id")
            };
            let req = api
                .client
                .get(api.base.join(&format!("{prefix}{id}"))?)
                .bearer_auth(&api.token);
            return Ok(decode(api.send("GET", req)?)?[key] == id);
        }
        "background" => {
            return Ok(
                api.call("GET", &["background-sounds", id, "preview"], None)?["url"].is_string(),
            );
        }
        // No metadata lookup for an uploaded disclosure clip. Create validates its ownership.
        "disclosure" => return Ok(true),
        _ => return Ok(false),
    };
    let target = api.call("GET", &[route, id], None)?;
    Ok(target[key] == id && target["workspace_id"] == workspace)
}
fn status(e: &anyhow::Error) -> Option<u16> {
    e.downcast_ref::<crate::Failure>()?.3
}

fn same_config(expected: &Value, actual: &Value) -> bool {
    match expected {
        Value::Object(map) => {
            actual.is_object() && map.iter().all(|(k, v)| same_config(v, &actual[k]))
        }
        Value::Array(arr) => actual.as_array().is_some_and(|xs| {
            arr.len() == xs.len() && arr.iter().zip(xs).all(|(x, y)| same_config(x, y))
        }),
        _ => expected == actual,
    }
}
fn import(api: &Api, m: &ArgMatches) -> Result<Output> {
    let t = read_bundle(required(m, "file"))?;
    let map = value(m, "map").map(load).transpose()?.unwrap_or(json!({}));
    if !map
        .as_object()
        .is_some_and(|o| o.keys().all(|k| t.dependencies.contains_key(k)))
    {
        return Err(input("Use only mapping paths listed in map_template."));
    }
    let dry = m.get_flag("dry-run");
    let info = crate::production::fetch_key_info(&api.client, api.base.as_str(), &api.token, true)?;
    let team = info.team_id.as_str();
    let ws = info.agent_workspace_id.as_deref().unwrap_or_default();
    let mut issues = Vec::<String>::new();
    let mut resolved = json!({});
    if team.is_empty() || ws.is_empty() || api.team_id.as_deref().is_some_and(|id| id != team) {
        issues.push("Unverified destination team or workspace".into())
    }
    for scope in ["agents:read", "agents:write"] {
        if !info.effective_scopes.iter().any(|s| s == scope) {
            issues.push(format!("Missing {scope}"))
        }
    }
    if string(&t.source, "team_id")? == team && string(&t.source, "workspace_id")? == ws {
        issues.push("Source and destination are identical. Use agent clone instead.".into())
    }
    if !dry && (value(m, "confirm-team") != Some(team) || value(m, "confirm-workspace") != Some(ws))
    {
        issues.push("Destination changed. Run --dry-run again.".into())
    }
    let id = digest(format!("agent-import-v1:{team}:{}", t.import_id))[..32].to_owned();
    let mut body = t.body.clone();
    let mut template = json!({});
    let mut manual = Vec::new();
    let mut tests = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let authorized = issues.is_empty();
    for (path, dep) in &t.dependencies {
        let kind = dep.kind.as_str();
        template[path] = Value::Null;
        let replacement = &map[path];
        if matches!(kind, "phone" | "integration") {
            manual.push(path);
            if replacement != "manual" {
                issues.push(format!(
                    "{path}: confirm \"manual\" and reconnect separately"
                ))
            }
            continue;
        }
        if let Some(section_kind) = section(path) {
            let valid = match path.as_str() {
                "/conversation/transfer_destinations" | "/webhooks/post_call" => replacement
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(Value::is_object)),
                _ => replacement.as_object().is_some_and(|o| !o.is_empty()),
            };
            if dep.required_secrets.iter().any(|p| {
                !replacement
                    .pointer(p)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty())
            }) {
                issues.push(format!(
                    "{path}: supply new signing secrets for protected webhooks"
                ));
                continue;
            }
            if !valid {
                issues.push(format!(
                    "{path}: provide destination {section_kind} configuration"
                ));
                continue;
            }
        } else {
            let Some(target) = replacement.as_str().filter(|s| !s.is_empty()) else {
                issues.push(format!("{path}: supply destination {kind} ID"));
                continue;
            };
            if !authorized {
                continue;
            }
            match verify_id(api, kind, target, ws) {
                Ok(true) => {}
                Ok(false) => {
                    issues.push(format!("{path}: invalid destination {kind} or workspace"));
                    continue;
                }
                Err(e) if matches!(status(&e), Some(403 | 404)) => {
                    issues.push(format!("{path}: {kind} missing or inaccessible"));
                    continue;
                }
                Err(e) => return Err(e),
            }
            if !seen.insert((path.rsplit_once('/').map(|x| x.0), target)) {
                issues.push(format!("{path}: duplicate destination ID"));
                continue;
            }
            resolved[path] = replacement.clone();
            if kind == "test" {
                tests.insert(target.to_owned());
                continue;
            }
        }
        *body["config"]
            .pointer_mut(path)
            .context("Invalid mapping path")? = replacement.clone();
    }
    let mut existing = false;
    let mut attached = BTreeSet::new();
    if authorized {
        match api.call("GET", &["agents", &id], None) {
            Ok(a) => {
                existing = true;
                if a["agent_id"] != id
                    || a["workspace_id"] != ws
                    || a["publication_state"] != "draft"
                    || a["name"] != body["name"]
                    || a["description"].as_str().unwrap_or_default() != body["description"]
                {
                    issues.push(
                        "Existing import changed or published. Inspect it before proceeding."
                            .into(),
                    );
                }
            }
            Err(e) if status(&e) == Some(404) => {}
            Err(e) => return Err(e),
        }
    }
    if existing && issues.is_empty() {
        verify_draft(api, &id, &body)?;
        attached = linked(api, &id, "tests", "test_id")?;
        if !attached.is_subset(&tests) {
            issues.push("Unexpected tests on existing draft. Inspect them before retrying.".into())
        }
    }
    let mut report = json!({
        "dry_run":dry,"team_id":team,"team_name":info.team_name,"workspace_id":ws,
        "agent_id":id,"existing":existing,"dependencies":t.dependencies,
        "map_template":template,"mapped_ids":resolved,"manual":manual,
        "blockers":issues,"ready":issues.is_empty(),"test_ids":tests
    });
    let mut message = format!(
        "Team: {} ({team})\nWorkspace: {ws}\n{} draft: {id}",
        one_line(info.team_name.as_deref().unwrap_or("Unknown")),
        if existing { "Existing" } else { "Planned" }
    );
    if dry || !issues.is_empty() {
        for (path, dep) in &t.dependencies {
            let src = dep.source_id.as_deref().unwrap_or("private configuration");
            let dst = resolved[path].as_str().unwrap_or_else(|| {
                if map[path].is_null() {
                    "missing"
                } else if manual.contains(&path) {
                    "manual"
                } else {
                    "provided"
                }
            });
            message.push_str(&format!(
                "\n{} {}: {} -> {}",
                path,
                dep.kind,
                one_line(src),
                one_line(dst)
            ));
        }
        for issue in &issues {
            message.push_str(&format!("\n- {issue}"))
        }
        if issues.is_empty() {
            message.push_str("\nReady for server validation. No changes made.")
        }
        return Ok(Output {
            exit: u8::from(!issues.is_empty()),
            data: report,
            human: message,
        });
    }
    if !existing {
        body["expected_workspace_id"] = json!(ws);
        body["import_id"] = json!(t.import_id);
        let created = api.call("POST", &["agents"], Some(&body))?;
        ensure!(
            created["agent_id"] == id
                && created["publication_state"] == "draft"
                && created["workspace_id"] == ws,
            "Unexpected creation receipt. Inspect the destination before retrying."
        );
        verify_draft(api, &id, &body).map_err(|err| {
            let message = format!(
                "Created draft {id}, but verification failed. Inspect it with get-draft-config and run import --dry-run with the same transfer file and mappings. {err}"
            );
            err.context(message)
        })?;
    }
    for test in tests.difference(&attached) {
        api.call("PUT", &["agents", &id, "tests", test], None)?;
    }
    if !tests.is_empty() {
        ensure!(
            linked(api, &id, "tests", "test_id")? == tests,
            "Check draft tests before retrying the same import"
        )
    }
    report["created"] = json!(!existing);
    report["publication_state"] = json!("draft");
    report["verified"] = json!(true);
    report["attached_tests"] = json!(tests.difference(&attached).collect::<Vec<_>>());
    Ok(Output::new(
        report,
        format!(
            "{} draft {id} in {team}/{ws}. {} tests, {} manual steps. Review before publishing.",
            if existing { "Verified" } else { "Created" },
            tests.len(),
            manual.len()
        ),
    ))
}

fn verify_draft(api: &Api, id: &str, body: &Value) -> Result<()> {
    let actual = api.call("GET", &["agents", id, "config"], None)?;
    let mut requested = Deps::new();
    let expected = writable(&body["config"], &mut requested)?;
    let mut private = Deps::new();
    let readback = writable(&actual, &mut private)?;
    // Opaque credentials are never returned. Compare the visible destination
    // values separately so a changed URL cannot be mistaken for a retry.
    for path in requested.keys().filter(|p| section(p).is_some()) {
        let wanted = body["config"]
            .pointer(path)
            .context("Missing requested settings")?;
        // Imports create a draft, even when verifying a retry. Compare against
        // create defaults without changing the request or an existing draft.
        let mut normalized;
        let wanted = if matches!(path.as_str(), "/llm/custom" | "/llm/fallback") {
            normalized = wanted.clone();
            if path == "/llm/custom" {
                apply_context_default(&mut normalized);
            } else if let Some(models) = normalized["models"].as_array_mut() {
                for model in models {
                    if let Some(custom) = model.get_mut("custom") {
                        apply_context_default(custom);
                    }
                }
            }
            &normalized
        } else {
            wanted
        };
        ensure!(
            private.contains_key(path)
                && actual
                    .pointer(path)
                    .is_some_and(|v| visible_match(wanted, v)),
            "Draft {id} has different destination settings. Inspect before retrying."
        );
    }
    ensure!(
        !private
            .keys()
            .any(|p| section(p).is_some() && !requested.contains_key(p)),
        "Draft {id} has additional private settings. Inspect before retrying."
    );
    ensure!(
        actual["agent_id"] == id && same_config(&expected, &readback),
        "Draft {id} differs from the transfer. Inspect get-draft-config before proceeding."
    );
    Ok(())
}

pub(super) fn execute(api: &Api, name: &str, m: &ArgMatches) -> Result<Output> {
    if name == "export" {
        export(api, m)
    } else {
        import(api, m)
    }
}

fn apply_context_default(custom: &mut Value) {
    if custom.is_object() && custom["send_session_context"].is_null() {
        custom["send_session_context"] = json!(false);
    }
}

fn visible_match(wanted: &Value, actual: &Value) -> bool {
    match wanted {
        Value::Object(fields) => {
            actual.is_object()
                && fields.iter().all(|(key, value)| match key.as_str() {
                    "secret" if !value.is_null() => actual["has_secret"] == true,
                    "api_key"
                    | "headers"
                    | "auth_password"
                    | "auth_username"
                    | "keep_previous_secret_for_seconds" => true,
                    _ => visible_match(value, &actual[key]),
                })
        }
        Value::Array(items) => actual.as_array().is_some_and(|xs| {
            xs.len() == items.len() && items.iter().zip(xs).all(|(x, y)| visible_match(x, y))
        }),
        _ => wanted == actual,
    }
}
