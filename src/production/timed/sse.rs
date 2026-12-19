use super::{Report, Snapshot, Timeline};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::io::{BufRead, Read};

#[derive(Deserialize)]
struct Event {
    audio_base64: String,
    chunk_seq: u64,
    chunk_audio_offset_sec: f64,
    alignment: Option<Snapshot>,
}

pub(super) fn request(
    client: &reqwest::blocking::Client,
    issuer: &str,
    bearer: &str,
    model: &str,
    payload: super::Payload,
    audio: &tokio::sync::mpsc::Sender<Vec<u8>>,
    started: std::time::Instant,
) -> Result<(u64, Report)> {
    let request = payload.attach(
        client
            .post(format!("{issuer}/v1/tts/stream/with-timestamp"))
            .bearer_auth(bearer)
            .header("model", model)
            .header("Accept", "text/event-stream"),
    )?;
    let response = crate::auth::send_once(
        request,
        "Timestamped synthesis",
        "Check team usage before generating again.",
    )
    .map_err(crate::production::synthesis_error)?;
    let headers = started.elapsed().as_millis() as u64;
    ensure!(
        response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream")),
        "Expected an SSE response."
    );
    let report = read(std::io::BufReader::new(response), |bytes| {
        audio.blocking_send(bytes).context("Audio consumer closed.")
    })?;
    Ok((headers, report))
}

pub(super) fn read(
    mut source: impl BufRead,
    mut deliver: impl FnMut(Vec<u8>) -> Result<()>,
) -> Result<Report> {
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut timeline = Timeline::default();
    let mut line = String::new();
    let mut data = String::new();
    let mut event = String::new();
    let mut first = true;
    loop {
        line.clear();
        let n = (&mut source)
            .take((LIMIT + 1) as u64)
            .read_line(&mut line)
            .map_err(|_| super::stream_error())?;
        ensure!(
            n <= LIMIT && data.len() + n <= LIMIT,
            "SSE event exceeds 16 MiB."
        );
        if n == 0 {
            ensure!(
                data.is_empty() && event.is_empty(),
                "Incomplete SSE event. Check team usage before trying again."
            );
            break;
        }
        let mut field = line.trim_end_matches(['\n', '\r']);
        if first {
            field = field.trim_start_matches('\u{feff}');
            first = false;
        }
        if !field.is_empty() {
            let (name, value) = field.split_once(':').unwrap_or((field, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match name {
                "event" => event = value.to_owned(),
                "data" => {
                    data.push_str(value);
                    data.push('\n');
                }
                _ => {}
            }
            continue;
        }
        if event == "error" {
            bail!("The service reported a synthesis error. Check team usage before trying again.");
        }
        if !data.is_empty() && (event.is_empty() || event == "message") {
            if data.trim() == "[DONE]" {
                break;
            }
            let msg: Event =
                serde_json::from_str(&data).context("Invalid timestamped SSE message.")?;
            timeline.observe(msg.chunk_seq, msg.chunk_audio_offset_sec, msg.alignment)?;
            if !msg.audio_base64.is_empty() {
                deliver(
                    STANDARD
                        .decode(msg.audio_base64)
                        .context("Invalid base64 MP3 data.")?,
                )?;
            }
        }
        event.clear();
        data.clear();
    }
    timeline.finish("sse")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::io::BufReader;

    fn event(seq: u64, offset: f64, bytes: &[u8], snapshot: Value) -> String {
        let value = json!({
            "chunk_seq":seq, "chunk_audio_offset_sec":offset,
            "audio_base64":STANDARD.encode(bytes), "alignment":snapshot
        });
        format!("data: {value}\r\n\r\n")
    }

    fn words(text: &str) -> Value {
        json!({"segments":[{"text":text, "start":0.125,"end":0.5}]})
    }

    #[test]
    fn fragmented_sse_replaces_snapshots_and_keeps_audio_in_wire_order() {
        let body = [
            "\u{feff}: keepalive\r\n\r\n".to_owned(),
            event(0, 0., b"one", Value::Null),
            event(0, 0., b"two", words("old")),
            event(0, 0., b"", words("first")),
            event(0, 0., b"three", Value::Null),
            event(1, 2.0, b"four", words("second")),
        ]
        .concat();
        let mut audio = Vec::new();
        let result = read(BufReader::with_capacity(2, body.as_bytes()), |bytes| {
            audio.extend(bytes);
            Ok(())
        })
        .unwrap();
        assert_eq!(audio, b"onetwothreefour");
        assert_eq!(result.alignment_status, "complete");
        assert_eq!(result.segments.len(), 2);
        assert_eq!(result.segments[0].text, "first");
        assert_eq!(result.segments[1].start, 2.125);
        assert_eq!(result.segments[1].end, 2.5);
    }

    #[test]
    fn missing_chunk_alignment_is_explicit() {
        let missing = event(0, 0., b"a", Value::Null);
        assert_eq!(
            read(missing.as_bytes(), |_| Ok(()))
                .unwrap()
                .alignment_status,
            "unavailable"
        );
        let body = missing + &event(1, 1., b"b", words("yes"));
        let result = read(body.as_bytes(), |_| Ok(())).unwrap();
        assert_eq!(result.alignment_status, "partial");
        assert_eq!(result.segments.len(), 1);
    }

    #[test]
    fn incomplete_events_bad_audio_and_invalid_word_times_fail() {
        let good = event(0, 0., b"a", words("test"));
        for bad in [
            good.trim_end().to_owned(),
            "event: error\ndata: {}\n\n".into(),
            "data: {\n\n".into(),
            good.replace("YQ==", "*"),
            good.replace("\"end\":0.5", "\"end\":-1"),
        ] {
            assert!(read(bad.as_bytes(), |_| Ok(())).is_err(), "{bad}");
        }
    }
}
