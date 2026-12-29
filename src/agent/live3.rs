//! Only expose known setup reasons. A provider message or mismatch detail
//! can contain the dial target, a private voice ID or other caller input.
use serde_json::Value;

const SETUP: &str = "live3_setup_unsupported";
const LANGUAGES: &str = "incompatible_languages";

pub(crate) fn setup_error(
    body: &[u8],
    step: &str,
    request_id: Option<&str>,
) -> Option<anyhow::Error> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let (code, summary, reasons, action) = match value["reason"].as_str()? {
        LANGUAGES => (
            LANGUAGES,
            "A speech or recognition model or voice does not support all configured languages.",
            vec![],
            "Check voice.speaking_language and voice.additional_voices. Built-in Live 3 voices support English only. Correct the draft before publishing. Never redial automatically.".to_owned(),
        ),
        SETUP => {
            let rows = value["mismatches"].as_array();
            let reasons: Vec<_> = ["unsupported_language", "invalid_config"]
                .into_iter()
                .filter(|reason| rows.is_some_and(|r| r.iter().any(|m| m["reason"] == *reason)))
                .collect();
            let action = guidance(&reasons);
            (SETUP, "Live 3 rejected the setup.", reasons, action)
        }
        _ => return None,
    };
    let mut message = format!("{step}: HTTP 422. {summary} {action}");
    if let Some(id) = request_id {
        message.push_str(&format!(" Request ID {id}."));
    }
    Some(anyhow::anyhow!(crate::Failure(
        "request_failed",
        1,
        message,
        Some(422),
        request_id.map(str::to_owned),
        Some(code.into()),
        crate::FailureDetails {
            reasons,
            next_action: Some(action),
            ..Default::default()
        }
    )))
}

pub(super) fn session_advice(refusal: &Value) -> Option<String> {
    if refusal["from"]["engine"] != "live3" {
        return None;
    }
    let reason = refusal["reason"].as_str()?;
    Some(format!(
        "Live 3 could not run this session. {}",
        guidance(&[reason])
    ))
}

fn guidance(reasons: &[&str]) -> String {
    let mut steps = Vec::new();
    if reasons.contains(&"unsupported_language") {
        steps.push("Choose a language supported by the selected voice.");
    }
    if reasons.contains(&"invalid_config") {
        steps.push("Check that the workspace can use this voice with Live 3.");
    }
    if reasons.contains(&"engine_unavailable") {
        steps.push("Check Live 3 availability for this workspace.");
    }
    if steps.is_empty() {
        steps.push("Check the Live 3 language and voice settings.");
    }
    steps.push("Never redial automatically. Get approval before placing another call.");
    steps.join(" ")
}
