use super::*;
use crate::terminal::one_line;

pub(super) const CAMPAIGN: &[(&str, &str)] = &[
    ("list", "list-campaigns"),
    ("create", "create-campaign"),
    ("get", "get-campaign"),
    ("report", "get-campaign-report"),
    ("update", "update-campaign"),
    ("delete", "delete-campaign"),
    ("start", "start-campaign"),
    ("pause", "pause-campaign"),
    ("resume", "resume-campaign"),
    ("stop", "stop-campaign"),
    ("contacts", "list-campaign-contacts"),
    ("add-contacts", "add-campaign-contacts"),
    ("clear-contacts", "clear-campaign-contacts"),
    ("contact", "get-campaign-contact"),
    ("remove-contact", "remove-campaign-contact"),
    ("export", "export-campaign"),
];
pub(super) const DO_NOT_CALL: &[(&str, &str)] = &[
    ("list", "list-do-not-call-numbers"),
    ("add", "add-do-not-call-numbers"),
    ("remove", "remove-do-not-call-numbers"),
    ("remove-entry", "remove-do-not-call-entry"),
];

// Apply the same safeguards to the full operation name and its short form.
pub(super) fn configure(cmd: Command, name: &str) -> Command {
    let cmd = match name {
        "get-campaign-report" => cmd.after_help("Read-only. outcomes.outdated quotes re-evaluation for the whole campaign in USD. Check outcomes_judging with 'fa agent campaign get CAMPAIGN_ID --json'. Use --json for all call breakdowns."),
        "list-campaign-contacts" | "export-campaign" => cmd.after_help("Get IDs from 'fa agent campaign report CAMPAIGN_ID'. --outcome matches exactly. --funnel-step includes later steps in the same funnel. Filters intersect."),
        "add-campaign-contacts" | "add-do-not-call-numbers" | "remove-do-not-call-numbers" =>
            cmd.after_help("Use --json to capture rejected or invalid rows. These cause exit 1 even when other rows succeeded. Check the result before retrying."),
        _ => cmd,
    };
    let risk = match name {
        "start-campaign" | "resume-campaign" => "Confirm scheduling or placing billable calls. Check the returned status and pause_reason.",
        "add-campaign-contacts" => "Confirm adding contacts. An active campaign can dial them immediately.",
        "stop-campaign" => "Permanently stop this campaign. Calls in progress finish.",
        "delete-campaign" => "Delete this campaign and its contacts. Call sessions remain.",
        "clear-campaign-contacts" => "Remove every contact from this draft.",
        "remove-campaign-contact" => "Remove this contact after any ongoing call finishes.",
        "remove-do-not-call-numbers" | "remove-do-not-call-entry" => "Allow the workspace to call the removed numbers again.",
        "export-campaign" => return cmd.arg(arg("output").short('o').required(true).value_name("FILE")
            .help("Save the CSV to a new file. Keep phone numbers and call analysis private.")),
        "create-campaign" => return cmd.after_help("Creates a draft without dialing. Include calling_hours (timezone, contact_timezone, windows, excluded_dates) in --body as needed. Use a unique --idempotency-key and reuse it with the same body on retry within 24 hours."),
        "update-campaign" => return cmd.after_help("Pass fields to update in --body, including calling_hours (timezone, contact_timezone, windows, excluded_dates). While running, calling_hours updates are limited to excluded_dates."),
        _ => return cmd,
    };
    cmd.arg(flag("yes").required(true).help(risk))
}

pub(super) fn export(api: &Api, req: RequestBuilder, dest: &Path) -> Result<Output> {
    if dest.try_exists()? {
        return Err(input("CSV output already exists. Choose a new filename."));
    }
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let mut response = api.send("GET", req.header("Accept", "text/csv"))?;
    let csv = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/csv"));
    ensure!(csv, "Expected a CSV response from the campaign export.");
    let bytes = io::copy(&mut response, file.as_file_mut())?;
    ensure!(bytes > 0, "Campaign export returned an empty CSV.");
    file.persist_noclobber(dest)?;
    Ok(Output::new(
        json!({"path":dest,"bytes":bytes}),
        format!(
            "Saved {} ({bytes} bytes)",
            one_line(&dest.to_string_lossy())
        ),
    ))
}

pub(super) fn result(name: &str, data: Value) -> Result<Output> {
    if data.is_null() {
        let message = match name {
            "delete-campaign" => "Campaign deleted.",
            "remove-campaign-contact" => "Contact removal accepted.",
            "clear-campaign-contacts" => "Draft contacts cleared.",
            "remove-do-not-call-entry" => "Do-not-call entry removed.",
            _ => return output_for(name, data),
        };
        return Ok(Output::new(data, message.into()));
    }
    if name == "resume-campaign" && data["status"] == "paused" {
        let reason = one_line(
            data["pause_reason"]
                .as_str()
                .unwrap_or("check the campaign details"),
        );
        let mut out = Output::new(data, format!("Campaign remains paused: {reason}"));
        out.exit = 1;
        return Ok(out);
    }
    // The service can accept only part of a batch with HTTP 200.
    let (count, errors) = match name {
        "add-campaign-contacts" => ("added", "rejected"),
        "add-do-not-call-numbers" => ("added", "invalid"),
        "remove-do-not-call-numbers" => ("removed", "invalid"),
        _ => return output_for(name, data),
    };
    let n = data[count].as_u64().context("Missing batch result count")?;
    let bad = data[errors]
        .as_array()
        .context("Missing batch result details")?
        .len();
    let mut output = Output::new(data, format!("{count}: {n}, {errors}: {bad}"));
    if bad != 0 {
        output.exit = 1;
        output.human.push_str(
            ". Accepted changes have already been applied. Check the list before retrying.",
        );
    }
    Ok(output)
}

pub(super) fn render_report(data: &Value) -> Option<String> {
    let outcomes = &data["outcomes"];
    let quote = &outcomes["outdated"];
    let mut lines = vec![
        format!(
            "Contacts called: {}  Answered: {}",
            data["called"].as_u64()?,
            data["answered"].as_u64()?
        ),
        format!(
            "Re-evaluation estimate (whole campaign): {} calls × USD {} = USD {}. No charge.",
            quote["calls"].as_u64()?,
            one_line(quote["rate_usd"].as_str()?),
            one_line(quote["amount_usd"].as_str()?)
        ),
    ];
    let row = |item: &Value| -> Option<String> {
        Some(format!(
            "  {} ({})  {}",
            one_line(item["name"].as_str()?),
            one_line(item["id"].as_str()?),
            item["contacts"].as_u64()?
        ))
    };
    for (i, funnel) in outcomes["funnels"].as_array()?.iter().enumerate() {
        lines.push(format!("Funnel {} (step or later)", i + 1));
        for step in funnel["steps"].as_array()? {
            lines.push(row(step)?);
        }
    }
    lines.push("Other outcomes".into());
    for item in outcomes["others"].as_array()? {
        lines.push(row(item)?);
    }
    lines.push(format!(
        "  other  {}\n  do_not_call  {}",
        outcomes["other"].as_u64()?,
        outcomes["do_not_call"].as_u64()?
    ));
    for group in data["not_answered"].as_array()? {
        lines.push(format!(
            "Unanswered ({}, {}): {}",
            if group["called"].as_bool()? {
                "called"
            } else {
                "not called"
            },
            one_line(group["status"].as_str()?),
            group["contacts"].as_u64()?
        ));
    }
    Some(lines.join("\n"))
}
