use super::*;
use crate::terminal::one_line;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Map;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
};

type Docs = BTreeMap<String, Value>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Project {
    agent_id: String,
    team_id: String,
    revision: String,
    config: Value,
    tools: Docs,
    tests: Docs,
    test_ids: Vec<String>,
    references: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}
fn url(api: &Api, id: &str) -> Result<Url> {
    let mut url = api.base.join("oauth/cli/agents/")?;
    if id.is_empty() || matches!(id, "." | "..") || id.contains(['/', '\\']) {
        return Err(input("Invalid Agent ID"));
    }
    url.path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(id)
        .push("project");
    Ok(url)
}
fn remote(api: &Api, url: Url) -> Result<Project> {
    Ok(auth::checked(
        api.client.get(url).bearer_auth(&api.token).send(),
        "Read Agent project",
    )?
    .json()?)
}
fn write(path: &Path, doc: &Project, replace: bool) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer_pretty(&mut file, doc)?;
    writeln!(file)?;
    file.as_file().sync_all()?;
    crate::persist_output(file, path, replace)?;
    Ok(())
}

fn lock_project_dir(dir: &Path) -> Result<fs::File> {
    #[cfg(unix)]
    {
        let lock = fs::File::open(dir)
            .with_context(|| format!("Cannot open project directory {}", dir.display()))?;
        lock.try_lock_exclusive()
            .context("Another project command is using this directory")?;
        let legacy = dir.join(".fishaudio.lock");
        if let Ok(meta) = fs::symlink_metadata(&legacy)
            && meta.is_file()
            && meta.len() == 0
        {
            let _ = fs::remove_file(&legacy);
        }
        Ok(lock)
    }
    #[cfg(not(unix))]
    {
        use sha2::{Digest, Sha256};
        let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        let hash = format!(
            "{:x}",
            Sha256::digest(canonical.to_string_lossy().as_bytes())
        );
        let lock_path =
            std::env::temp_dir().join(format!("fishaudio-project-{}.lock", &hash[..16]));
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)?;
        lock.try_lock_exclusive()
            .context("Another project command is using this directory")?;
        Ok(lock)
    }
}

fn is_new_alias(key: &str) -> bool {
    key.strip_prefix("new:")
        .is_some_and(|s| !s.trim().is_empty())
}

fn attached_tool_ids(config: &Value) -> BTreeSet<String> {
    config
        .get("tools")
        .and_then(|t| t.get("tool_ids"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

// Section fields such as defaults, headers and examples replace their entire maps or arrays.
fn changed_fields(current: &Value, desired: &Value) -> Result<Map<String, Value>> {
    let old = current
        .as_object()
        .context("Expected an object in remote project")?;
    let new = desired
        .as_object()
        .ok_or_else(|| input("Project sections must be JSON objects"))?;
    if old.keys().any(|key| !new.contains_key(key)) {
        return Err(input(
            "A field was removed. Use an explicit null, empty object or array as supported by the API.",
        ));
    }
    Ok(new
        .iter()
        .filter(|(k, v)| old.get(*k) != Some(*v))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect())
}

fn resource_changes(
    kind: &str,
    current: &Docs,
    desired: &Docs,
    attached_ids: &BTreeSet<String>,
) -> Result<(Docs, Docs)> {
    let mut edits = Docs::new();
    let mut creations = Docs::new();
    for id in current.keys() {
        if !desired.contains_key(id) && attached_ids.contains(id) {
            return Err(input(&format!(
                "{kind} entry '{id}' is still attached. Remove it from {} to detach it, or keep its definition in {kind}.",
                if kind == "tools" {
                    "config.tools.tool_ids"
                } else {
                    "test_ids"
                }
            )));
        }
    }
    for (id, doc) in desired {
        if let Some(old_doc) = current.get(id) {
            let diff = changed_fields(old_doc, doc)?;
            if !diff.is_empty() {
                edits.insert(id.clone(), Value::Object(diff));
            }
        } else if is_new_alias(id) {
            if !doc.is_object() {
                return Err(input(&format!(
                    "New {kind} entry '{id}' must be a JSON object."
                )));
            }
            creations.insert(id.clone(), doc.clone());
        } else {
            return Err(input(&format!(
                "Unknown {kind} entry '{id}'. Use an existing ID in {} or prefix a new definition with 'new:<alias>'.",
                if kind == "tools" {
                    "config.tools.tool_ids"
                } else {
                    "test_ids"
                }
            )));
        }
    }
    Ok((edits, creations))
}

struct Plan {
    patch: Map<String, Value>,
    shared: Docs,
    new_tools: Docs,
    new_tests: Docs,
}

fn changes(current: &Project, desired: &Project) -> Result<Plan> {
    let mut patch = Map::new();
    let mut shared = Docs::new();
    let mut config = Map::new();
    for (section, new) in changed_fields(&current.config, &desired.config)? {
        let old = &current.config[&section];
        let change = if new.is_object() && old.is_object() {
            Value::Object(changed_fields(old, &new)?)
        } else {
            new
        };
        config.insert(section, change);
    }
    if !config.is_empty() {
        patch.insert("config".into(), Value::Object(config));
    }
    let desired_tool_ids = attached_tool_ids(&desired.config);
    let desired_test_ids: BTreeSet<String> = desired.test_ids.iter().cloned().collect();
    let (tool_edits, new_tools) =
        resource_changes("tools", &current.tools, &desired.tools, &desired_tool_ids)?;
    let (test_edits, new_tests) =
        resource_changes("tests", &current.tests, &desired.tests, &desired_test_ids)?;

    // Validate any "new:" references in tool_ids / test_ids have matching definitions.
    for id in &desired_tool_ids {
        if id.starts_with("new:") && !new_tools.contains_key(id) {
            return Err(input(&format!(
                "config.tools.tool_ids references '{id}', which is missing from tools."
            )));
        }
    }
    for id in &desired_test_ids {
        if id.starts_with("new:") && !new_tests.contains_key(id) {
            return Err(input(&format!(
                "test_ids references '{id}', which is missing from tests."
            )));
        }
    }

    for (kind, edits) in [("tools", tool_edits), ("tests", test_edits)] {
        for key in edits.keys() {
            if let Some(ids) = current.references.get(kind).and_then(|m| m.get(key))
                && ids.iter().any(|id| id != &current.agent_id)
            {
                shared.insert(format!("{kind}/{key}"), json!(ids));
            }
        }
        if !edits.is_empty() {
            patch.insert(kind.into(), json!(edits));
        }
    }
    let mut wanted = desired.test_ids.clone();
    wanted.sort();
    wanted.dedup();
    if wanted != current.test_ids {
        patch.insert("test_ids".into(), json!(wanted));
    }
    Ok(Plan {
        patch,
        shared,
        new_tools,
        new_tests,
    })
}

// Values can contain webhook or service credentials, including arbitrary custom headers.
// Keep placeholders reviewable while omitting literal header values from terminal logs.
fn review(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let header = map.contains_key("name") && map.contains_key("value");
            for (key, child) in map {
                if ((header && key == "value")
                    || matches!(
                        key.as_str(),
                        "secret" | "api_key" | "password" | "access_token" | "authorization"
                    ))
                    && child.is_string()
                {
                    *child = json!("[redacted]");
                } else {
                    review(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(review),
        _ => {}
    }
}

fn find_literal_secrets(path: &str, value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            let header = map.contains_key("name") && map.contains_key("value");
            for (key, child) in map {
                let child_path = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                let sensitive = (header && key == "value")
                    || matches!(
                        key.as_str(),
                        "secret" | "api_key" | "password" | "access_token" | "authorization"
                    );
                if sensitive
                    && let Some(s) = child.as_str()
                    && !s.trim().is_empty()
                    && s != "[redacted]"
                {
                    found.push(child_path);
                } else {
                    find_literal_secrets(&child_path, child, found);
                }
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                find_literal_secrets(&format!("{path}/{idx}"), item, found);
            }
        }
        _ => {}
    }
}

fn different_paths(path: &str, local: &Value, remote: &Value, result: &mut Vec<String>) {
    if local == remote {
        return;
    }
    if let (Some(left), Some(right)) = (local.as_object(), remote.as_object()) {
        for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
            let name = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
            match (left.get(key), right.get(key)) {
                (Some(l), Some(r)) => different_paths(&name, l, r, result),
                _ => result.push(name),
            }
        }
    } else {
        result.push(path.to_owned());
    }
}

fn collect_diffs(path: &str, before: &Value, after: &Value, out: &mut Vec<Value>) {
    if before == after {
        return;
    }
    if let (Some(left), Some(right)) = (before.as_object(), after.as_object()) {
        for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
            let name = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
            match (left.get(key), right.get(key)) {
                (Some(l), Some(r)) => collect_diffs(&name, l, r, out),
                (Some(l), None) => out.push(json!({"path": name, "before": l, "after": null})),
                (None, Some(r)) => out.push(json!({"path": name, "before": null, "after": r})),
                (None, None) => {}
            }
        }
    } else {
        out.push(json!({"path": path, "before": before, "after": after}));
    }
}

fn project_diffs(before: &Project, after: &Project) -> Vec<Value> {
    let mut left = json!({
        "config": before.config,
        "tools": before.tools,
        "tests": before.tests,
        "test_ids": before.test_ids,
    });
    let mut right = json!({
        "config": after.config,
        "tools": after.tools,
        "tests": after.tests,
        "test_ids": after.test_ids,
    });
    review(&mut left);
    review(&mut right);
    let mut out = Vec::new();
    collect_diffs("", &left, &right, &mut out);
    out
}

fn format_diff_value(v: &Value) -> String {
    match v {
        Value::String(s) => format!("{:?}", one_line(s)),
        _ => one_line(&v.to_string()),
    }
}

fn render_diffs(diffs: &[Value]) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in diffs {
        let path = entry["path"].as_str().unwrap_or("/");
        lines.push(format!("  {path}"));
        if !entry["before"].is_null() {
            lines.push(format!("    - {}", format_diff_value(&entry["before"])));
        }
        if !entry["after"].is_null() {
            lines.push(format!("    + {}", format_diff_value(&entry["after"])));
        }
    }
    lines
}

// Keep write-only values outside the file and out of diff/receipt output.
fn resolve_env(value: &mut Value, resolve: bool) -> Result<()> {
    match value {
        Value::Object(map) if map.contains_key("$env") => {
            let name = map["$env"]
                .as_str()
                .filter(|s| {
                    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                })
                .ok_or_else(|| input("An environment reference must contain a variable name"))?;
            ensure!(
                map.len() == 1,
                "An environment reference must contain only $env"
            );
            if resolve {
                *value = Value::String(
                    std::env::var(name).with_context(|| format!("Set {name} before pushing"))?,
                );
            }
        }
        Value::Object(map) => {
            for child in map.values_mut() {
                resolve_env(child, resolve)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                resolve_env(child, resolve)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn execute(api: &Api, cmd: &str, m: &ArgMatches) -> Result<Output> {
    let dir = Path::new(required(m, "dir"));
    if cmd == "pull" {
        fs::create_dir_all(dir)?;
    }
    let _lock = lock_project_dir(dir)?;
    let path = dir.join("agent.json");
    if cmd == "pull" {
        let force = m.get_flag("force");
        if path.exists() && !force {
            return Err(input(
                "agent.json already exists. Pass --force to overwrite or pull into a new directory.",
            ));
        }
        let id = required(m, "agent_id");
        let doc = remote(api, url(api, id)?)?;
        ensure!(doc.agent_id == id, "Unexpected Agent in project response");
        write(&path, &doc, force)?;
        let mut secret_paths = Vec::new();
        find_literal_secrets("/config", &doc.config, &mut secret_paths);
        for (tid, tdoc) in &doc.tools {
            find_literal_secrets(&format!("/tools/{tid}"), tdoc, &mut secret_paths);
        }
        for (tid, tdoc) in &doc.tests {
            find_literal_secrets(&format!("/tests/{tid}"), tdoc, &mut secret_paths);
        }
        if !secret_paths.is_empty() {
            eprintln!(
                "Warning: pulled agent.json contains literal header/secret values at: {}. Replace them with {{\"$env\":\"VAR_NAME\"}} before committing to Git.",
                secret_paths.join(", ")
            );
        }
        let human = format!(
            "Pulled agent {} (revision {}) to {}\nTools: {} · Tests: {}",
            id,
            one_line(&doc.revision),
            one_line(&path.display().to_string()),
            doc.tools.len(),
            doc.tests.len()
        );
        return Ok(Output::new(
            json!({
                "path": path,
                "agent_id": id,
                "team_id": doc.team_id,
                "revision": doc.revision,
                "tools": doc.tools.len(),
                "tests": doc.tests.len()
            }),
            human,
        ));
    }
    let original = fs::read(&path).context("Cannot read agent.json. Pull the Agent first.")?;
    let local: Project = serde_json::from_slice(&original)?;
    let endpoint = url(api, &local.agent_id)?;
    ensure!(
        api.team()? == local.team_id,
        "Switch to the team recorded in agent.json"
    );
    let current = remote(api, endpoint.clone())?;
    ensure!(
        current.team_id == local.team_id && current.agent_id == local.agent_id,
        "Remote project identity mismatch"
    );
    if cmd == "push" && current.revision != local.revision {
        return Err(failure(
            "draft_conflict",
            1,
            "Remote project changed. Pull into another directory (or pull --force after backing up) and reconcile your edits.",
        ));
    }
    if cmd == "diff" && local.revision != current.revision {
        let mut paths = Vec::new();
        different_paths("", &json!(local), &json!(current), &mut paths);
        let diffs = project_diffs(&current, &local);
        let mut lines = vec![format!(
            "Remote changed: local revision {} != remote revision {}",
            one_line(&local.revision),
            one_line(&current.revision)
        )];
        lines.extend(render_diffs(&diffs));
        lines.push("Next: pull to another directory and compare agent.json before pushing.".into());
        let mut out = Output::new(
            json!({
                "changed": true,
                "remote_changed": true,
                "differing_paths": paths,
                "diffs": diffs,
                "local_revision": local.revision,
                "remote_revision": current.revision,
                "next": "Pull to another directory and compare agent.json before pushing."
            }),
            lines.join("\n"),
        );
        if m.get_flag("exit-code") {
            out.exit = 1;
        }
        return Ok(out);
    }
    let Plan {
        mut patch,
        shared,
        mut new_tools,
        mut new_tests,
    } = changes(&current, &local)?;
    if cmd == "diff" {
        let mut preview = Value::Object(patch);
        let mut preview_new_tools = json!(new_tools);
        let mut preview_new_tests = json!(new_tests);
        resolve_env(&mut preview, false)?;
        resolve_env(&mut preview_new_tools, false)?;
        resolve_env(&mut preview_new_tests, false)?;
        review(&mut preview);
        review(&mut preview_new_tools);
        review(&mut preview_new_tests);
        let diffs = project_diffs(&current, &local);
        let changed = preview.as_object().is_some_and(|m| !m.is_empty())
            || !new_tools.is_empty()
            || !new_tests.is_empty()
            || !diffs.is_empty();
        let mut data = json!({
            "changed": changed,
            "remote_changed": current.revision != local.revision,
            "changes": preview,
            "diffs": diffs,
            "affected_shared_resources": shared
        });
        if !new_tools.is_empty() || !new_tests.is_empty() {
            data["pending_creations"] = json!({
                "tools": preview_new_tools,
                "tests": preview_new_tests,
            });
        }
        let human = if !changed {
            format!("No changes (revision {}).", one_line(&current.revision))
        } else {
            let mut lines = vec![format!(
                "Local changes against revision {}:",
                one_line(&current.revision)
            )];
            lines.extend(render_diffs(&diffs));
            if !new_tools.is_empty() {
                lines.push(format!(
                    "New tools to create: {}",
                    new_tools.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            if !new_tests.is_empty() {
                lines.push(format!(
                    "New tests to create: {}",
                    new_tests.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            if !shared.is_empty() {
                lines.push(format!(
                    "Shared resources affected (requires --update-shared on push): {}",
                    shared.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            lines.join("\n")
        };
        let mut out = Output::new(data, human);
        if m.get_flag("exit-code") && changed {
            out.exit = 1;
        }
        return Ok(out);
    }
    if patch.is_empty() && new_tools.is_empty() && new_tests.is_empty() {
        return Ok(Output::new(
            json!({"changed": false, "revision": current.revision}),
            format!(
                "No changes to push (revision {}).",
                one_line(&current.revision)
            ),
        ));
    }
    let confirmed = m.get_flag("update-shared");
    if !shared.is_empty() && !confirmed {
        return Err(input(&format!(
            "Shared changes affect {}. Review 'fa agent diff' and pass --update-shared to confirm.",
            serde_json::to_string(&shared)?
        )));
    }
    // Validate and resolve all $env placeholders BEFORE issuing any write API calls.
    for body in new_tools.values_mut() {
        resolve_env(body, true)?;
    }
    for body in new_tests.values_mut() {
        resolve_env(body, true)?;
    }
    let mut patch_preview = Value::Object(patch.clone());
    resolve_env(&mut patch_preview, true)?;

    let mut created_tools = BTreeMap::new();
    for (alias, body) in &new_tools {
        let created = api.call("POST", &["tools"], Some(body))?;
        let id = created["tool_id"]
            .as_str()
            .or_else(|| created["id"].as_str())
            .filter(|s| !s.is_empty())
            .context("Missing tool_id in created tool response")?
            .to_owned();
        created_tools.insert(alias.clone(), id);
    }
    let mut created_tests = BTreeMap::new();
    for (alias, body) in &new_tests {
        let mut req_body = body.clone();
        if let Some(obj) = req_body.as_object_mut()
            && !obj.contains_key("agent_ids")
        {
            obj.insert("agent_ids".into(), json!([local.agent_id]));
        }
        let created = api.call("POST", &["tests"], Some(&req_body))?;
        let id = created["test_id"]
            .as_str()
            .or_else(|| created["id"].as_str())
            .filter(|s| !s.is_empty())
            .context("Missing test_id in created test response")?
            .to_owned();
        created_tests.insert(alias.clone(), id);
    }

    if !created_tools.is_empty() {
        let mut tool_ids: Vec<String> = local
            .config
            .get("tools")
            .and_then(|t| t.get("tool_ids"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|id| {
                created_tools
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| id.to_owned())
            })
            .collect();
        for server_id in created_tools.values() {
            if !tool_ids.contains(server_id) {
                tool_ids.push(server_id.clone());
            }
        }
        let cfg = patch
            .entry("config".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let cfg_obj = cfg.as_object_mut().context("Invalid config patch")?;
        let tools_section = cfg_obj
            .entry("tools".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        let tools_obj = tools_section
            .as_object_mut()
            .context("Invalid config.tools patch")?;
        tools_obj.insert("tool_ids".into(), json!(tool_ids));
    }
    if !created_tests.is_empty() {
        let mut test_ids: Vec<String> = local
            .test_ids
            .iter()
            .map(|id| created_tests.get(id).cloned().unwrap_or_else(|| id.clone()))
            .collect();
        for server_id in created_tests.values() {
            if !test_ids.contains(server_id) {
                test_ids.push(server_id.clone());
            }
        }
        test_ids.sort();
        test_ids.dedup();
        patch.insert("test_ids".into(), json!(test_ids));
    }

    patch.insert("revision".into(), json!(current.revision));
    patch.insert("update_shared".into(), json!(confirmed));
    let mut body = Value::Object(patch);
    resolve_env(&mut body, true)?;
    let updated: Project = auth::send_once(
        api.client
            .patch(endpoint)
            .bearer_auth(&api.token)
            .json(&body),
        "Push Agent project",
        "Pull into a new directory and compare the server state before retrying.",
    )?
    .json()?;
    ensure!(
        updated.team_id == local.team_id && updated.agent_id == local.agent_id,
        "Unexpected project in push receipt"
    );
    ensure!(
        fs::read(&path)? == original,
        "Draft saved remotely. Local file changed during push; pull to another directory to reconcile."
    );
    write(&path, &updated, true)?;
    let mut receipt = json!({
        "changed": true,
        "path": path,
        "revision": updated.revision,
        "affected_shared_resources": shared
    });
    if !created_tools.is_empty() {
        receipt["created_tools"] = json!(created_tools);
    }
    if !created_tests.is_empty() {
        receipt["created_tests"] = json!(created_tests);
    }
    let mut lines = vec![format!(
        "Pushed agent {} -> revision {}",
        local.agent_id,
        one_line(&updated.revision)
    )];
    if !created_tools.is_empty() {
        lines.push(format!("Created tools: {}", created_tools.len()));
    }
    if !created_tests.is_empty() {
        lines.push(format!("Created tests: {}", created_tests.len()));
    }
    Ok(Output::new(receipt, lines.join("\n")))
}
