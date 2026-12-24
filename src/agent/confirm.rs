use super::*;

// Fail before credential resolution, remote lookups, or reading a piped body.
// A JSON input stream must never double as the answer to a prompt.
pub(super) fn preflight(name: &str, m: &ArgMatches, terminal: bool) -> Result<()> {
    validate_knowledge_source(name, m)?;
    let stdin_body = m
        .try_get_one::<String>("body")
        .ok()
        .flatten()
        .is_some_and(|s| s == "-");
    if terminal && !stdin_body {
        return Ok(());
    }
    let sip_import = m
        .try_get_one::<String>("sip-config")
        .ok()
        .flatten()
        .is_some();
    let message = match name {
        "publish" if !m.get_flag("yes") => {
            "Review the agent and draft, then pass --yes to publish without a prompt."
        }
        "create-phone-call" if !m.get_flag("yes") => {
            "Review the agent, caller and destination, then pass --yes to place a billable call without a prompt."
        }
        "purchase-or-import-phone-number" if !sip_import && !m.get_flag("yes") => {
            "Managed numbers charge a full month upfront and releasing does not refund prepaid time (SIP imports have no monthly rental fee). Review the request, then pass --yes without a prompt."
        }
        "release-phone-number" if !m.get_flag("yes") => {
            "Releasing a phone number is permanent and does not refund prepaid monthly fees. Pass --yes without a prompt."
        }
        "delete-agent-sessions" if !m.get_flag("dry-run") && !m.get_flag("yes") => {
            "Preview the session IDs with --dry-run. Pass --yes to permanently delete session data without a prompt."
        }
        "delete" if value(m, "confirm-name").is_none() => {
            "Non-interactive deletion requires --confirm-name EXACT_NAME."
        }
        _ => return Ok(()),
    };
    Err(failure("confirmation_required", 2, message))
}

pub(super) fn prompt(question: &str) -> Result<String> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{question}")?;
    stderr.flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line)
}

fn answer(line: &str) -> Result<&str> {
    let complete = line.strip_suffix('\n').ok_or_else(|| input("Cancelled."))?;
    Ok(complete.strip_suffix('\r').unwrap_or(complete))
}

pub(super) fn confirm_yes(question: &str, ask: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    let line = ask(&format!("{question} [y/N] "))?;
    if !matches!(
        answer(&line)?.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ) {
        return Err(input("Cancelled."));
    }
    Ok(())
}

pub(super) fn operation(
    api: &Api,
    name: &str,
    m: &ArgMatches,
    body: Option<&Value>,
    ask: impl FnOnce(&str) -> Result<String>,
) -> Result<()> {
    let team = || {
        api.team_id
            .as_deref()
            .map(|s| format!(" in team {s:?}"))
            .unwrap_or_default()
    };
    let question = match name {
        "delete" => {
            let id = required(m, "agent_id");
            let agent = api.call("GET", &["agents", id], None)?;
            ensure!(
                string(&agent, "agent_id")? == id,
                "Unexpected agent ID in confirmation lookup"
            );
            let current = string(&agent, "name")?;
            let line;
            let typed = match value(m, "confirm-name") {
                Some(s) => s,
                None => {
                    line = ask(&format!(
                        "Permanently delete agent {current:?} ({id:?}){}?\nType the full agent name to confirm: ",
                        team()
                    ))?;
                    answer(&line)?
                }
            };
            if typed != current {
                return Err(input("Agent name does not match. Deletion cancelled."));
            }
            return Ok(());
        }
        "publish" => {
            let id = required(m, "agent_id");
            let mut effect = format!(
                "Publish agent {id:?}{}? New sessions will use this version.",
                team()
            );
            if let Some(body) = body {
                if !body["config"].is_null() {
                    effect.push_str(" This also updates the draft from the supplied config.");
                }
                if let Some(hash) = body["expected_config_hash"].as_str() {
                    effect.push_str(&format!(" Expected draft hash: {hash:?}."));
                }
            }
            effect
        }
        "create-phone-call" => {
            let body = body.ok_or_else(|| input("Missing call body."))?;
            let field = |key: &str| {
                body[key]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
                    .ok_or_else(|| input(&format!("Invalid or missing call field: {key}.")))
            };
            let agent = field("agent_id")?;
            let from = field("phone_number_id")?;
            let to = phone::e164(field("to_number")?).map_err(|msg| input(&msg))?;
            if let Some(key) = value(m, "idempotency-key")
                && (key.trim().is_empty() || reqwest::header::HeaderValue::from_str(key).is_err())
            {
                return Err(input("Use a non-empty, valid --idempotency-key."));
            }
            format!(
                "Place a real, billable call with agent {agent:?}{} from number ID {from:?} to {to}?",
                team()
            )
        }
        "purchase-or-import-phone-number" => {
            if m.try_get_one::<String>("sip-config")
                .ok()
                .flatten()
                .is_some()
            {
                return Ok(());
            }
            let body = body.ok_or_else(|| input("Missing phone number payload."))?;
            let number = body["phone_number"]
                .as_str()
                .map(crate::terminal::one_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "this phone number".into());
            if body["provider"] == "sip" {
                format!(
                    "Import SIP phone number {number}{} (no monthly rental fee)?",
                    team()
                )
            } else {
                format!(
                    "Purchase managed phone number {number}{}? A full month is charged upfront and renews monthly; releasing later does not refund prepaid time (SIP imports have no monthly rental fee).",
                    team()
                )
            }
        }
        "release-phone-number" => {
            let id = required(m, "phone_number_id");
            format!(
                "Permanently release phone number {id:?}{}? Prepaid monthly fees are not refunded and the number may be reassigned to someone else.",
                team()
            )
        }
        _ => return Ok(()),
    };
    if !m.get_flag("yes") {
        confirm_yes(&question, ask)?;
    }
    Ok(())
}
