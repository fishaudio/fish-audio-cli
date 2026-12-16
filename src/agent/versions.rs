use super::*;
use std::collections::HashSet;

fn changed() -> anyhow::Error {
    failure(
        "live_version_changed",
        1,
        "Could not confirm the live version. Read it again before using this configuration.",
    )
}

pub(super) fn live(api: &Api, id: &str) -> Result<Value> {
    let mut cursors = HashSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut request = api
            .request("GET", &["agents", id, "versions"])?
            .query(&[("page_size", "100")]);
        if let Some(c) = &cursor {
            request = request.query(&[("cursor", c)]);
        }
        let page = decode(api.send("GET", request)?)?;
        let versions = page["versions"]
            .as_array()
            .context("Missing version list")?;
        // Rollback can put the live version on a later page.
        if let Some(row) = versions.iter().find(|v| v["is_live"] == true) {
            let number = row["version_number"]
                .as_u64()
                .context("Missing live version number")?;
            let detail = api.call(
                "GET",
                &["agents", id, "versions", &number.to_string()],
                None,
            )?;
            if detail["is_live"] != true
                || detail["version_number"] != number
                || !detail["config"].is_object()
                || detail["config"]
                    .get("agent_id")
                    .is_some_and(|agent| agent != id)
                || detail["config_hash"] != row["config_hash"]
            {
                return Err(changed());
            }
            return Ok(detail);
        }
        if !page["has_more"]
            .as_bool()
            .context("Invalid version pagination")?
        {
            return Err(if versions.is_empty() && cursor.is_none() {
                failure(
                    "agent_not_published",
                    1,
                    "This agent has no published version. Use get-draft-config to read the draft.",
                )
            } else {
                changed()
            });
        }
        let next = string(&page, "next_cursor")?.to_owned();
        ensure!(cursors.insert(next.clone()), "Repeated version cursor");
        cursor = Some(next);
    }
}

pub(super) fn publish_output(data: Value, summary: bool) -> Result<Output> {
    let (Some(number), Some(live), Some(hash), Some(created)) = (
        data["version_number"].as_u64(),
        data["is_live"].as_bool(),
        data["config_hash"].as_str(),
        data["created"].as_bool(),
    ) else {
        if summary {
            return Err(failure(
                "invalid_publish_receipt",
                1,
                "Incomplete publish receipt. Check the live version before retrying.",
            ));
        }
        return output_for("publish", data);
    };
    let action = if created { "Created" } else { "Reused" };
    let state = if live { "live" } else { "not live" };
    let human = format!(
        "{action} v{number} ({state})  {}",
        crate::terminal::one_line(hash)
    );
    let output = if summary {
        json!({"version_number":number, "is_live":live, "config_hash":hash, "created":created})
    } else {
        data
    };
    Ok(Output::new(output, human))
}
