use super::workspace::invalid;
use crate::auth::send_once;
use crate::media::{play_file, validate_wav};
use crate::{Output, auth, terminal};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use clap::Args;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
};
#[derive(Args)]
pub(crate) struct Design {
    /// Describe how the voice should sound (up to 2000 characters)
    instruction: String,
    /// Preview script (up to 150 characters)
    #[arg(long)]
    text: Option<String>,
    /// Language of the preview (e.g. en or zh)
    #[arg(long)]
    language: Option<String>,
    /// Number of candidate previews to generate (1 to 4)
    #[arg(short = 'n', long = "count", default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=4))]
    count: u8,
    /// Random seed for reproducible previews
    #[arg(long, allow_hyphen_values = true)]
    seed: Option<i64>,
    /// Speaking speed multiplier (0.5 to 2.0)
    #[arg(long)]
    speed: Option<f64>,
    /// Diffusion sampling steps (1 to 100)
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100))]
    num_step: Option<u32>,
    /// Classifier-free guidance scale (0.0 to 20.0)
    #[arg(long)]
    guidance_scale: Option<f64>,
    /// Instruction guidance scale (0.0 to 20.0)
    #[arg(long)]
    instruct_guidance_scale: Option<f64>,
    /// Save the preview to a new WAV file (with -n > 1, writes STEM-1.wav..STEM-N.wav)
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Also play a saved preview
    #[arg(long)]
    play: bool,
    /// Use FISH_API_KEY with voice_design:write
    #[arg(long)]
    use_api_key: bool,
}

#[derive(Deserialize)]
struct Designs {
    candidates: Vec<Candidate>,
}
#[derive(Deserialize)]
struct Candidate {
    id: String,
    audio_base64: String,
    signature: Option<String>,
    text: Option<String>,
    duration_ms: u64,
    instruct: Option<String>,
    language: Option<String>,
    // Structured features are optional on the public endpoint.
    features: Option<Value>,
}

impl Candidate {
    fn receipt(&self, output: Option<&Path>) -> Result<Value> {
        let mut item = json!({
            "candidate_id": self.id,
            "duration_ms": self.duration_ms,
            "text": self.text,
            "signature": self.signature,
            "output": output.map(std::path::absolute).transpose()?,
        });
        if let Some(instruct) = &self.instruct {
            item["instruct"] = json!(instruct);
        }
        if let Some(language) = &self.language {
            item["language"] = json!(language);
        }
        if let Some(features) = self.features.as_ref().filter(|v| v.is_object()) {
            item["features"] = features.clone();
        }
        Ok(item)
    }
}

fn output_paths(base: &Path, count: u8) -> Result<Vec<PathBuf>> {
    if base
        .extension()
        .is_none_or(|v| !v.eq_ignore_ascii_case("wav"))
    {
        return Err(invalid("Choose a new .wav output filename."));
    }
    if count == 1 {
        if base.try_exists()? {
            return Err(invalid("Choose a new .wav output filename."));
        }
        return Ok(vec![base.to_path_buf()]);
    }
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("Choose a new .wav output filename."))?;
    let parent = base.parent().unwrap_or(Path::new(""));
    let mut paths = Vec::with_capacity(usize::from(count));
    for i in 1..=count {
        let p = parent.join(format!("{stem}-{i}.wav"));
        if p.try_exists()? {
            return Err(invalid(&format!(
                "Output {} already exists. Choose a new filename.",
                terminal::one_line(&p.display().to_string())
            )));
        }
        paths.push(p);
    }
    Ok(paths)
}

pub(super) fn execute(
    args: Design,
    client: &Client,
    issuer: &str,
    json_mode: bool,
) -> Result<Output> {
    if args.instruction.trim().is_empty()
        || args.instruction.chars().count() > 2000
        || args
            .text
            .as_ref()
            .is_some_and(|v| v.trim().is_empty() || v.chars().count() > 150)
        || args.language.as_ref().is_some_and(|v| v.trim().is_empty())
    {
        return Err(invalid(
            "Use a description of 1–2000 characters, and a preview script of 1–150 characters if supplied.",
        ));
    }
    if args
        .speed
        .is_some_and(|s| !s.is_finite() || !(0.5..=2.0).contains(&s))
    {
        return Err(invalid("Use --speed between 0.5 and 2.0."));
    }
    if args
        .guidance_scale
        .is_some_and(|v| !v.is_finite() || !(0.0..=20.0).contains(&v))
    {
        return Err(invalid("Use --guidance-scale between 0.0 and 20.0."));
    }
    if args
        .instruct_guidance_scale
        .is_some_and(|v| !v.is_finite() || !(0.0..=20.0).contains(&v))
    {
        return Err(invalid(
            "Use --instruct-guidance-scale between 0.0 and 20.0.",
        ));
    }
    let destinations = match &args.output {
        Some(out) => Some(output_paths(out, args.count)?),
        None => {
            if json_mode {
                return Err(invalid(
                    "Use -o FILE.wav with --json to keep the design preview.",
                ));
            }
            None
        }
    };
    let mut temps = Vec::with_capacity(usize::from(args.count));
    if let Some(paths) = &destinations {
        let dir = paths[0]
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        for _ in 0..args.count {
            temps.push(tempfile::Builder::new().suffix(".wav").tempfile_in(dir)?);
        }
    } else {
        for _ in 0..args.count {
            temps.push(tempfile::Builder::new().suffix(".wav").tempfile()?);
        }
    }
    let loading = terminal::loading("Designing voice", json_mode);
    let token = auth::business_key(args.use_api_key, "voice_design:write")?;
    let mut body = json!({"instruction":args.instruction,"n":args.count});
    if let Some(text) = args.text {
        body["reference_text"] = text.into();
    }
    if let Some(lang) = args.language {
        body["language"] = lang.into();
    }
    if let Some(seed) = args.seed {
        body["seed"] = seed.into();
    }
    if let Some(speed) = args.speed {
        body["speed"] = speed.into();
    }
    if let Some(num_step) = args.num_step {
        body["num_step"] = num_step.into();
    }
    if let Some(scale) = args.guidance_scale {
        body["guidance_scale"] = scale.into();
    }
    if let Some(scale) = args.instruct_guidance_scale {
        body["instruct_guidance_scale"] = scale.into();
    }
    let results = generate_candidates(client, issuer, &token, &body, args.count)?;
    for (temp, (_, wav)) in temps.iter_mut().zip(&results) {
        temp.write_all(wav)?;
        temp.flush()?;
    }
    drop(loading);
    if let Some(paths) = &destinations {
        for (temp, out) in temps.into_iter().zip(paths) {
            crate::persist_output(temp, out, false)
                .context("Could not save the candidate WAV without overwriting")?;
        }
        if args.play {
            for out in paths {
                play_file(out)?;
            }
        }
    } else {
        for temp in &temps {
            play_file(temp.path())?;
        }
    }
    if results.len() == 1 {
        let (candidate, _) = &results[0];
        let output = destinations.as_ref().map(|p| &p[0]);
        let human = match output {
            Some(path) => format!(
                "Saved {} ({} ms)",
                terminal::one_line(&path.display().to_string()),
                candidate.duration_ms
            ),
            None => format!("Played design preview ({} ms)", candidate.duration_ms),
        };
        let mut receipt = candidate.receipt(output.map(PathBuf::as_path))?;
        receipt["instruction"] = args.instruction.into();
        return Ok(Output::new(receipt, human));
    }
    let mut items = Vec::with_capacity(results.len());
    let mut lines = Vec::with_capacity(results.len());
    for (idx, (candidate, _)) in results.iter().enumerate() {
        let output = destinations.as_ref().map(|p| &p[idx]);
        let mut item = candidate.receipt(output.map(PathBuf::as_path))?;
        item["index"] = (idx + 1).into();
        items.push(item);
        match output {
            Some(path) => lines.push(format!(
                "#{}: Saved {} ({} ms)",
                idx + 1,
                terminal::one_line(&path.display().to_string()),
                candidate.duration_ms
            )),
            None => lines.push(format!(
                "#{}: Played design preview ({} ms)",
                idx + 1,
                candidate.duration_ms
            )),
        }
    }
    Ok(Output::new(
        json!({"instruction": args.instruction, "count": results.len(), "candidates": items}),
        lines.join("\n"),
    ))
}

fn generate_candidates(
    client: &Client,
    issuer: &str,
    token: &str,
    body: &serde_json::Value,
    expected: u8,
) -> Result<Vec<(Candidate, Vec<u8>)>> {
    let res = send_once(
        client
            .post(format!("{issuer}/v1/voice-design"))
            .header("model", "voice-design-1")
            .bearer_auth(token)
            .json(body),
        "Design voice",
        "A repeat request can incur another charge.",
    )?;
    // Bound memory before decoding the requested candidates.
    let max: u64 = 32 * 1024 * 1024 * u64::from(expected);
    let mut payload = Vec::new();
    res.take(max + 1)
        .read_to_end(&mut payload)
        .context("Voice Design response interrupted. A repeat request can incur another charge.")?;
    ensure!(
        payload.len() as u64 <= max,
        "Voice Design response too large."
    );
    let result: Designs = serde_json::from_slice(&payload)
        .context("Invalid Voice Design response. A repeat request can incur another charge.")?;
    ensure!(
        result.candidates.len() == usize::from(expected),
        "Expected {expected} design candidate(s), received {}.",
        result.candidates.len()
    );
    let mut decoded = Vec::with_capacity(result.candidates.len());
    for candidate in result.candidates {
        let wav = STANDARD
            .decode(&candidate.audio_base64)
            .context("Invalid candidate audio encoding")?;
        validate_wav(&wav)?;
        decoded.push((candidate, wav));
    }
    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};
    use tiny_http::{Response as MockResponse, Server};

    fn wav() -> Vec<u8> {
        let mut out = b"RIFF".to_vec();
        out.extend(38u32.to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend([1, 0, 1, 0]);
        out.extend(16000u32.to_le_bytes());
        out.extend(32000u32.to_le_bytes());
        out.extend([2, 0, 16, 0]);
        out.extend(b"data");
        out.extend(2u32.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn rejects_truncated_empty_and_non_audio_wav() {
        let valid = wav();
        assert!(validate_wav(&valid).is_ok());
        assert!(validate_wav(&valid[..valid.len() - 1]).is_err());
        let mut no_data = valid.clone();
        no_data[36..40].copy_from_slice(b"INFO");
        assert!(validate_wav(&no_data).is_err());
        for size in 0..=12 {
            assert!(validate_wav(&valid[..size]).is_err());
        }
    }

    #[test]
    fn design_returns_original_signed_bytes_and_sends_the_request_once() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let audio = wav();
        let encoded = STANDARD.encode(&audio);
        let worker = thread::spawn(move || {
            let mut request = server
                .recv_timeout(Duration::from_secs(4))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), "/v1/voice-design");
            assert!(request.headers().iter().any(|h|h.field.equiv("Authorization") && h.value.as_str()=="Bearer fixture"));
            assert!(
                request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("model") && h.value.as_str() == "voice-design-1")
            );
            let payload: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
            assert_eq!(payload, json!({"n":1,"instruction":"Warm voice"}));
            request.respond(MockResponse::from_string(json!({"candidates":[{"id":"candidate-1","duration_ms":2,"audio_base64":encoded,"signature":"test-signature"}]}).to_string())).unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let mut results = generate_candidates(
            &client,
            &base,
            "fixture",
            &json!({"n":1,"instruction":"Warm voice"}),
            1,
        )
        .unwrap();
        worker.join().unwrap();
        let (candidate, decoded) = results.pop().unwrap();
        assert_eq!(decoded, audio);
        assert_eq!(candidate.signature.as_deref(), Some("test-signature"));
        assert!(candidate.text.is_none());
    }

    #[test]
    fn receipt_keeps_candidate_metadata_and_never_embeds_the_audio() {
        let candidate: Candidate = serde_json::from_value(json!({
            "id": "voice-2", "duration_ms": 10, "audio_base64": "not-in-the-receipt",
            "instruct": "Warm alto", "language": "en",
            "features": {"tone": "warm", "age": "young"}
        }))
        .unwrap();
        let receipt = candidate.receipt(None).unwrap();
        assert_eq!(receipt["features"]["tone"], "warm");
        assert_eq!(receipt["instruct"], "Warm alto");
        assert_eq!(receipt["language"], "en");
        assert!(receipt.get("audio_base64").is_none());
    }

    #[test]
    fn multi_candidate_output_paths_number_files_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("voice.wav");
        let paths = output_paths(&base, 3).unwrap();
        assert_eq!(
            paths,
            vec![
                dir.path().join("voice-1.wav"),
                dir.path().join("voice-2.wav"),
                dir.path().join("voice-3.wav"),
            ]
        );
    }
}
