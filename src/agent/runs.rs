use super::*;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

pub(super) fn verdict(batch: &Value, id: &str, key: &str) -> Result<(bool, Option<String>)> {
    let runs = batch["runs"]
        .as_array()
        .context("Missing individual test results")?;
    let count = batch["run_count"].as_u64().context("Missing run count")?;
    let mut unique = HashSet::new();
    let mut hashes = HashSet::new();
    let mut passed = count > 0
        && count == runs.len() as u64
        && batch["passed"] == count
        && ["queued", "running", "failed", "errors", "cancelled"]
            .iter()
            .all(|k| batch[k] == 0);
    for run in runs {
        passed &= run["status"] == "passed"
            && run["agent_id"] == id
            && run["batch_id"] == key
            && run["needs_review"] == false
            && unique.insert(string(run, "run_id")?)
            && run["test_id"].as_str().is_some_and(|s| !s.is_empty());
        if let Some(hash) = run["config_hash"].as_str().filter(|s| !s.is_empty()) {
            hashes.insert(hash);
        } else {
            passed = false;
        }
    }
    let hash = (hashes.len() == 1).then(|| hashes.into_iter().next().unwrap().to_owned());
    Ok((passed && hash.is_some(), hash))
}
pub(super) fn check(api: &Api, m: &ArgMatches) -> Result<Output> {
    let agent = required(m, "agent_id");
    let batch = if let Some(key) = value(m, "batch") {
        key.to_owned()
    } else {
        let created = api.call(
            "POST",
            &["agents", agent, "tests", "run"],
            Some(&json!({"all":true})),
        )?;
        string(&created, "batch_id")?.to_owned()
    };
    let credential = if api.key { " --use-api-key" } else { "" };
    eprintln!(
        "Test batch {batch}. Resume with: fa agent check {agent} --batch {batch}{credential}"
    );
    let deadline = Instant::now() + Duration::from_secs(*m.get_one::<u64>("timeout").unwrap());
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failure(
                "test_timeout",
                1,
                &format!("Timed out waiting for test batch {batch}."),
            ));
        }
        let req = api
            .request("GET", &["agents", agent, "test-batches", &batch])?
            .query(&[("include_runs", "true")])
            .timeout(remaining.min(Duration::from_secs(30)));
        let result = decode(api.send("GET", req)?)?;
        ensure!(
            result["agent_id"] == agent && result["batch_id"] == batch,
            "Unexpected test batch in response"
        );
        if result["completed"] == true && result["status"] == "completed" {
            let (ok, hash) = verdict(&result, agent, &batch)?;
            let publish = hash
                .as_ref()
                .filter(|_| ok)
                .map(|h| json!({"expected_config_hash":h}));
            let human = render_check(&result, &batch, ok, hash.as_deref());
            let mut report = Output::new(
                json!({"passed":ok,"batch":result,"publish_body":publish}),
                human,
            );
            if !ok {
                report.exit = 1;
            }
            return Ok(report);
        }
        ensure!(
            result["status"] == "running" && result["completed"] == false,
            "Unknown batch state; resume using the batch ID"
        );
        std::thread::sleep(
            Duration::from_secs(2).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn render_check(batch: &Value, batch_id: &str, ok: bool, hash: Option<&str>) -> String {
    use crate::terminal::one_line;
    let passed = batch["passed"].as_u64().unwrap_or(0);
    let total = batch["run_count"].as_u64().unwrap_or(0);
    let failed = batch["failed"].as_u64().unwrap_or(0);
    let errors = batch["errors"].as_u64().unwrap_or(0);
    let cancelled = batch["cancelled"].as_u64().unwrap_or(0);
    let mut header = format!(
        "{} · {passed}/{total} passed · batch {}",
        if ok { "PASS" } else { "FAIL" },
        one_line(batch_id)
    );
    if failed > 0 || errors > 0 || cancelled > 0 {
        header.push_str(&format!(
            " (failed {failed}, errors {errors}, cancelled {cancelled})"
        ));
    }
    let mut lines = vec![header];
    if let Some(runs) = batch["runs"].as_array() {
        for run in runs {
            let status = run["status"].as_str().unwrap_or("unknown").to_uppercase();
            let label = run["test_name"]
                .as_str()
                .or_else(|| run["test_id"].as_str())
                .unwrap_or("test");
            let run_id = run["run_id"].as_str().unwrap_or("");
            let mut row = format!("  [{status}] {} ({})", one_line(label), one_line(run_id));
            if run["needs_review"] == true {
                row.push_str("  [needs review]");
            }
            if let Some(reason) = run["reason"]
                .as_str()
                .or_else(|| run["error"].as_str())
                .filter(|s| !s.trim().is_empty())
            {
                row.push_str(&format!(" — {}", one_line(reason)));
            }
            lines.push(row);
        }
    }
    if ok && let Some(h) = hash {
        lines.push(format!(
            "Ready to publish (expected_config_hash: {}).",
            one_line(h)
        ));
    }
    lines.join("\n")
}
