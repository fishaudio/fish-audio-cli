use super::*;
use std::collections::HashSet;

const EFFECT: &str = "Permanently remove transcripts, recordings and post-call analysis. Session stubs and billing records remain.";
const RECOVERY: &str =
    "Check each ID with 'fa agent sessions get ID' before retrying. Do not replay the whole batch.";

pub(super) fn configure(cmd: Command) -> Command {
    cmd.about("Permanently delete data for 1 to 100 sessions")
        .arg(Arg::new("ids").help("IDs from fa agent sessions list").num_args(1..=100).value_name("SESSION_ID").required_unless_present("body"))
        .arg(arg("body").value_name("FILE|-").conflicts_with("ids")
            .help("Read a JSON object with a session_ids array instead of positional IDs"))
        .arg(flag("dry-run").conflicts_with("yes").help("Look up the key's team and preview unique IDs without deleting or checking individual sessions"))
        .arg(arg("team-id").help("Require the authenticated team to match this ID before deletion"))
        .arg(flag("yes").help("Confirm irreversible deletion without prompting. Required in scripts and with --body -"))
        .after_help(format!("Preview: fa agent sessions delete SESSION_ID [SESSION_ID...] --dry-run --json\n{EFFECT}\nThe selected IDs can belong to any workspace in the team. Duplicate IDs are processed once.\nExit 0 on deletion requires a deleted outcome for every ID, including previously deleted sessions. Inspect results[] on exit 1. {RECOVERY}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    session_ids: Vec<String>,
}

fn targets(m: &ArgMatches) -> Result<Vec<String>> {
    let mut ids = if let Some(path) = value(m, "body") {
        let reader: Box<dyn io::Read> = if path == "-" {
            Box::new(io::stdin().lock())
        } else {
            Box::new(std::fs::File::open(path).map_err(|_| input("Cannot open session ID file."))?)
        };
        serde_json::from_reader::<_, Batch>(io::BufReader::new(reader))
            .map_err(|_| input("Use a JSON object with only a session_ids array of strings."))?
            .session_ids
    } else {
        m.get_many::<String>("ids")
            .expect("required IDs")
            .cloned()
            .collect()
    };
    if !(1..=100).contains(&ids.len())
        || ids.iter().any(|id| {
            id.is_empty()
                || id.chars().count() > 200
                || id.chars().any(char::is_whitespace)
                || crate::terminal::one_line(id) != *id
        })
    {
        return Err(input(
            "Supply 1 to 100 session IDs of 1 to 200 characters each, without whitespace or control characters.",
        ));
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    Ok(ids)
}

pub(super) fn execute(
    api: &Api,
    req: RequestBuilder,
    m: &ArgMatches,
    ask: impl FnOnce(&str) -> Result<String>,
) -> Result<Output> {
    let ids = targets(m)?;
    let dry = m.get_flag("dry-run");
    let yes = m.get_flag("yes");
    let expected = value(m, "team-id");
    if dry || !yes || expected.is_some() {
        let info =
            crate::production::fetch_key_info(&api.client, api.base.as_str(), &api.token, true)?;
        if info.team_id.trim().is_empty()
            || api.team_id.as_deref().is_some_and(|id| id != info.team_id)
            || expected.is_some_and(|id| id != info.team_id)
        {
            return Err(input(
                "Team mismatch. Check your credentials and preview again with --dry-run.",
            ));
        }
        let mut lines = vec![format!("Team: {:?}", info.team_id)];
        if let Some(name) = &info.team_name {
            lines.push(format!("Team name: {name:?}"));
        }
        if let Some(ws) = &info.agent_workspace_id {
            lines.push(format!(
                "Key owner's workspace: {ws:?} (deletion applies to the team)"
            ));
        }
        lines.push(format!("{} unique session ID(s): {ids:?}", ids.len()));
        lines.push(EFFECT.to_owned());
        if dry {
            lines.push("Preview only. No session lookup or deletion performed.".into());
            return Ok(Output::new(
                json!({"dry_run":true, "team_id":info.team_id, "team_name":info.team_name,
                "agent_workspace_id":info.agent_workspace_id, "scope":"team", "count":ids.len(), "session_ids":ids, "effect":EFFECT}),
                lines.join("\n"),
            ));
        }
        lines.push("Delete these sessions?".into());
        confirm::confirm_yes(&lines.join("\n"), ask)?;
    }
    let response = auth::send_once(
        req.json(&json!({"session_ids":ids})),
        "Delete sessions",
        RECOVERY,
    )?;
    let data = response.json::<Value>().map_err(|_| unconfirmed())?;
    result(&ids, data)
}

fn unconfirmed() -> anyhow::Error {
    failure(
        "outcome_unconfirmed",
        1,
        &format!("Incomplete or unexpected session deletion response. {RECOVERY}"),
    )
}

fn result(ids: &[String], data: Value) -> Result<Output> {
    let rows = data["results"].as_array().ok_or_else(unconfirmed)?;
    let mut pending: HashSet<_> = ids.iter().map(String::as_str).collect();
    let mut lines = Vec::new();
    let mut success = true;
    for row in rows {
        let id = row["session_id"].as_str().ok_or_else(unconfirmed)?;
        if !pending.remove(id) {
            return Err(unconfirmed());
        }
        let outcome = row["outcome"].as_str().ok_or_else(unconfirmed)?;
        success &= outcome == "deleted";
        lines.push(format!("{id:?}  {}", crate::terminal::one_line(outcome)));
    }
    if !pending.is_empty() {
        return Err(unconfirmed());
    }
    if !success {
        lines.push(RECOVERY.to_owned());
    }
    Ok(Output {
        data,
        human: lines.join("\n"),
        exit: u8::from(!success),
    })
}
