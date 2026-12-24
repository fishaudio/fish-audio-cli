use super::campaign::{CAMPAIGN, DO_NOT_CALL};
use super::*;
use rand::RngCore;

const PHONE: &[(&str, &str)] = &[
    ("search", "search-available-phone-numbers"),
    ("list", "list-phone-numbers"),
    ("get", "get-phone-number"),
    ("buy", "purchase-or-import-phone-number"),
    ("import", "purchase-or-import-phone-number"),
    ("update", "update-phone-number"),
    ("release", "release-phone-number"),
];
const SESSIONS: &[(&str, &str)] = &[
    ("list", "list-agent-sessions"),
    ("get", "get-agent-session"),
    ("delete", "delete-agent-sessions"),
];
const CALL: &[(&str, &str)] = &[
    ("start", "create-phone-call"),
    ("list", "list-agent-sessions"),
    ("get", "get-agent-session"),
    ("end", "end-agent-session"),
    ("recording", "get-agent-session-recording"),
];

pub(crate) fn catalog_command(name: &str) -> String {
    for (group, actions) in [
        ("phone", PHONE),
        ("call", CALL),
        ("sessions", SESSIONS),
        ("campaign", CAMPAIGN),
        ("do-not-call", DO_NOT_CALL),
    ] {
        if let Some((short, _)) = actions.iter().find(|(_, canonical)| *canonical == name) {
            return format!("fa agent {group} {short}");
        }
    }
    format!("fa agent {name}")
}

pub(super) fn e164(s: &str) -> std::result::Result<String, String> {
    let digits = s.strip_prefix('+').unwrap_or("");
    if (2..=15).contains(&digits.len())
        && !digits.starts_with('0')
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        Ok(s.into())
    } else {
        Err("Use an E.164 phone number beginning with + and the country code.".into())
    }
}
pub(super) fn confirm_call_arg() -> Arg {
    flag("yes").help("Confirm a real, billable call without prompting. Required without a terminal")
}
pub(super) fn commands(mut root: Command) -> Command {
    for (group, about, actions) in [
        (
            "campaign",
            "Manage outbound campaigns and contacts. Inspect sessions with fa agent call list --campaign-id ID",
            CAMPAIGN,
        ),
        (
            "do-not-call",
            "Manage the workspace list of numbers excluded from outbound calls",
            DO_NOT_CALL,
        ),
        (
            "phone",
            "Find, rent, import and manage phone numbers",
            PHONE,
        ),
        (
            "call",
            "Place an outbound call, check a session and download its recording",
            CALL,
        ),
        (
            "sessions",
            "List, inspect or permanently delete session data",
            SESSIONS,
        ),
    ] {
        let mut parent = Command::new(group)
            .about(about)
            .subcommand_required(true)
            .arg_required_else_help(true);
        for &(short, canonical) in actions {
            let cmd = match (group, short) {
                ("phone", "buy") => Command::new(short).about("Rent an available US managed number (charges a full month upfront)")
                    .arg(arg("number").required(true).value_parser(e164).help("E.164 number from the available inventory"))
                    .arg(arg("label").help("Label for the new number"))
                    .arg(arg("agent").help("Assign incoming calls to this Agent"))
                    .arg(flag("yes").help("Confirm managed number purchase (full month prepaid upfront; non-refundable on release)"))
                    .after_help("Managed numbers charge a full month upfront before purchase and renew on the 1st (UTC). Releasing later does not refund prepaid time. SIP imports have no monthly rental fee (see fa agent phone import --help).\nSearch inventory first with fa agent phone search --country-code US. If a purchase times out or fails with an unknown outcome, run fa agent phone list before retrying."),
                ("phone", "update") => Command::new(short)
                    .about("Rename a number or assign its incoming calls to an Agent")
                    .arg(pos("phone_number_id").help("Owned number ID from fa agent phone list"))
                    .arg(arg("label").help("New label"))
                    .arg(arg("agent").help("Agent ID for incoming calls").conflicts_with("unassign"))
                    .arg(flag("unassign").help("Remove the incoming Agent assignment"))
                    .arg(arg("body").value_name("FILE|-").conflicts_with_all(["label", "agent", "unassign"])
                        .help("Complete update payload for advanced settings"))
                    .group(clap::ArgGroup::new("changes").args(["label", "agent", "unassign", "body"]).multiple(true).required(true)),
                ("phone", "import") => Command::new(short).about("Import your own SIP number and trunk configuration (no monthly rental fee)")
                    .arg(arg("sip-config").required(true).value_name("FILE|-").help("SIP JSON payload with provider=sip; use a protected file or stdin"))
                    .after_help("Importing your own SIP number has no monthly rental fee. Inspect the SIP fields with: fa api show POST /v1/agent/phone-numbers --schema --json"),
                ("call", "start") => Command::new(short).about("Call a recipient from an owned number with a published Agent")
                    .arg(arg("agent").required(true).help("Published Agent ID"))
                    .arg(arg("from-number-id").required(true).help("Owned number ID from fa agent phone list"))
                    .arg(arg("to").required(true).value_parser(e164).help("Recipient phone number in E.164 format"))
                    .arg(arg("idempotency-key").help("Reuse this key and the same arguments to recover a request within 24 hours"))
                    .arg(confirm_call_arg())
                    .after_help("Example: fa agent call start --agent AGENT_ID --from-number-id NUMBER_ID --to +12025550123 --idempotency-key CALL_KEY --json\nUse the returned session_id with fa agent call get SESSION_ID. For advanced overrides use fa agent create-phone-call --body FILE."),
                _ => root.find_subcommand(canonical).expect("bundled phone command").clone().name(short),
            };
            let cmd = if short == "end" {
                cmd.arg(flag("yes").help("Confirm this action"))
            } else {
                cmd
            };
            parent = parent.subcommand(cmd);
        }
        root = root.subcommand(parent);
    }
    root
}
fn confirm(m: &ArgMatches, prompt: &str) -> Result<()> {
    if m.get_flag("yes") {
        return Ok(());
    }
    if !(io::stdin().is_terminal() && io::stderr().is_terminal()) {
        return Err(input("Add --yes to confirm in scripts."));
    }
    eprint!("{prompt} [y/N] ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Err(input("Cancelled."));
    }
    Ok(())
}

pub(super) fn resolve(args: &ArgMatches) -> Result<(&str, &ArgMatches)> {
    let (group, m) = args.subcommand().expect("required command");
    let entries = match group {
        "phone" => PHONE,
        "call" => CALL,
        "sessions" => SESSIONS,
        "campaign" => CAMPAIGN,
        "do-not-call" => DO_NOT_CALL,
        _ => return Ok((group, m)),
    };
    let (short, m) = m.subcommand().expect("required phone action");
    if short == "end" {
        confirm(m, &format!("End session {}?", required(m, "session_id")))?;
    }
    let name = entries
        .iter()
        .find(|(s, _)| *s == short)
        .expect("registered phone action")
        .1;
    Ok((name, m))
}
pub(super) fn body(m: &ArgMatches) -> Result<Option<Value>> {
    let get = |key| m.try_get_one::<String>(key).ok().flatten();
    if let Some(to) = get("to") {
        return Ok(Some(
            json!({"agent_id":required(m,"agent"),"phone_number_id":required(m,"from-number-id"),"to_number":to}),
        ));
    }
    if let Some(number) = get("number") {
        let mut data = json!({"provider":"twilio","phone_number":number});
        for (arg, field) in [("agent", "agent_id"), ("label", "label")] {
            if let Some(v) = get(arg) {
                data[field] = json!(v);
            }
        }
        return Ok(Some(data));
    }
    if let Ok(Some(unassign)) = m.try_get_one::<bool>("unassign")
        && get("body").is_none()
    {
        let mut data = json!({});
        if let Some(label) = get("label") {
            data["label"] = json!(label);
        }
        if let Some(agent) = get("agent") {
            data["agent_id"] = json!(agent);
        } else if *unassign {
            data["agent_id"] = Value::Null;
        }
        return Ok(Some(data));
    }
    if let Some(path) = get("sip-config") {
        let data = crate::read_json(path)?;
        if data["provider"] != "sip" {
            return Err(input(
                "SIP import requires provider=sip. Use 'fa agent phone buy' for a managed number.",
            ));
        }
        return Ok(Some(data));
    }
    Ok(None)
}
fn idempotency_key() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("fa-{:032x}", u128::from_be_bytes(bytes))
}

// Both command forms use the same single submission and recovery rules.
// Keep machine diagnostics parseable even when the CLI generates the key.
pub(super) fn place_call(mut req: RequestBuilder, m: &ArgMatches) -> Result<Output> {
    let recovery = if value(m, "idempotency-key").is_none() {
        let key = idempotency_key();
        if !matches!(m.try_get_one::<bool>("json"), Ok(Some(true))) {
            eprintln!("Call idempotency key: {key}. Keep it with the original request.");
        }
        req = req.header("Idempotency-Key", &key);
        format!(
            "Check the session before retrying. To recover within 24 hours, use the identical body and --idempotency-key {key}."
        )
    } else {
        "Check the session before retrying. To recover within 24 hours, reuse the original --idempotency-key and identical body.".into()
    };
    let response = auth::send_once(req, "Place call", &recovery)?;
    let data = decode(response).map_err(|_| {
        failure(
            "outcome_unconfirmed",
            1,
            &format!("Invalid call response. {recovery}"),
        )
    })?;
    output_for("create-phone-call", data)
}
