use super::{Voice, valid_id};
use crate::auth::send_once;
use crate::{Output, auth, failure, terminal};
use anyhow::{Context, Result, ensure};
use clap::Args;
use reqwest::blocking::{
    Client, RequestBuilder,
    multipart::{Form, Part},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

#[derive(Args, Default)]
pub(super) struct Workspace {
    /// Select a workspace within the authenticated team (defaults to its default workspace)
    #[arg(long)]
    workspace: Option<String>,
    /// Use FISH_API_KEY instead of the signed-in team
    #[arg(long)]
    use_api_key: bool,
}

#[derive(Args, Default)]
pub(crate) struct Lookup {
    /// Look up voices in your team's workspace
    #[arg(long)]
    pub(super) mine: bool,
    #[command(flatten)]
    target: Workspace,
}

pub(super) fn invalid(message: &str) -> anyhow::Error {
    failure("invalid_input", 2, message)
}

fn bearer(_client: &Client, use_key: bool, scope: &str) -> Result<String> {
    auth::business_key(
        use_key,
        if scope == auth::READ {
            "models:read"
        } else {
            "models:write"
        },
    )
}

impl Workspace {
    fn authorize(
        &self,
        mut request: RequestBuilder,
        client: &Client,
        scope: &str,
    ) -> Result<RequestBuilder> {
        if let Some(workspace) = &self.workspace {
            if !valid_id(workspace) {
                return Err(invalid("Use a 32-character hexadecimal workspace ID."));
            }
            request = request.header("X-Workspace-Id", workspace);
        }
        Ok(request.bearer_auth(bearer(client, self.use_api_key, scope)?))
    }
}

impl Lookup {
    pub(super) fn endpoint(&self, issuer: &str) -> Result<String> {
        if self.mine {
            return Ok(format!("{issuer}/oauth/cli/voices"));
        }
        if self.target.workspace.is_some() || self.target.use_api_key {
            return Err(invalid(
                "Add --mine to use a workspace or API key for lookup.",
            ));
        }
        Ok(format!("{issuer}/model"))
    }
    pub(super) fn authorize(
        &self,
        request: RequestBuilder,
        client: &Client,
    ) -> Result<RequestBuilder> {
        if self.mine {
            self.target.authorize(request, client, auth::READ)
        } else {
            Ok(request)
        }
    }
}

#[derive(Args)]
pub(crate) struct Create {
    /// Name of the private voice
    #[arg(long)]
    title: String,
    /// Audio sample (repeat for multiple recordings)
    #[arg(long = "audio", required_unless_present = "from_design")]
    audio: Vec<PathBuf>,
    /// Import the signed original WAV and transcript from a voice design JSON receipt
    #[arg(long, value_name = "RECEIPT.json", conflicts_with_all = ["audio", "texts", "signatures"])]
    from_design: Option<PathBuf>,
    /// Select candidate number (1..=4) from a multi-candidate --from-design receipt
    #[arg(long, requires = "from_design", value_parser = clap::value_parser!(u8).range(1..=4))]
    candidate: Option<u8>,
    /// Transcript for each sample, in the same order
    #[arg(long = "text")]
    texts: Vec<String>,
    /// Voice Design candidate signature for each unmodified WAV
    #[arg(long = "signature")]
    signatures: Vec<String>,
    /// Override the design description (use an empty string to omit it)
    #[arg(long)]
    description: Option<String>,
    /// Upload a local image instead of using a default cover
    #[arg(long)]
    cover: Option<PathBuf>,
    /// Supply tags instead of candidate suggestions (repeat for multiple tags)
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// Do not save the signed design audio as a preview
    #[arg(long)]
    no_sample: bool,
    #[command(flatten)]
    target: Workspace,
}

#[derive(Args)]
pub(crate) struct Update {
    id: String,
    #[arg(long)]
    title: Option<String>,
    #[arg(long)]
    description: Option<String>,
    #[command(flatten)]
    target: Workspace,
}

#[derive(Args)]
pub(crate) struct Delete {
    id: String,
    /// Confirm permanent deletion of this voice ID
    #[arg(long)]
    yes: bool,
    #[command(flatten)]
    target: Workspace,
}

fn voice_url(issuer: &str, id: &str) -> Result<String> {
    if !valid_id(id) {
        return Err(invalid("Use a 32-character hexadecimal voice ID."));
    }
    Ok(format!(
        "{issuer}/oauth/cli/voices/{}",
        id.to_ascii_lowercase()
    ))
}

#[derive(Deserialize)]
struct DesignReceipt {
    instruction: Option<String>,
    instruct: Option<String>,
    features: Option<Value>,
    signature: Option<String>,
    output: Option<PathBuf>,
    text: Option<String>,
    candidates: Option<Vec<DesignReceipt>>,
}

// Candidate features are optional hints. Only use the selected candidate and
// never infer speaker traits from the words it was asked to read.
fn suggested_tags(features: Option<&Value>) -> Vec<String> {
    let Some(features) = features else {
        return vec![];
    };
    let field = |name: &str| features[name].as_str().unwrap_or("").trim().to_lowercase();
    let mut tags = Vec::new();
    let mut add = |tag: &str| {
        if !tag.is_empty() && !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_owned());
        }
    };
    match field("gender").as_str() {
        "male" | "男声" | "男" => add("male"),
        "female" | "女声" | "女" => add("female"),
        "neutral" | "non-binary" | "androgynous" | "中性" => add("neutral"),
        _ => {}
    }
    match field("age").as_str() {
        "young" | "young adult" | "teen" | "20s" | "30s" | "年轻" | "青年" => add("young"),
        "middle_aged" | "middle aged" | "middle-aged" | "mature" | "40s" | "50s" | "中年" => {
            add("middle-aged")
        }
        "elderly" | "senior" | "old" | "60s" | "70s" | "80s" | "老年" => add("old"),
        _ => {}
    }
    for key in ["tone", "emotion", "accent", "pacing"] {
        for tag in field(key).split([',', '，']) {
            add(tag.trim());
        }
    }
    for word in field("description").split(|c: char| !c.is_alphanumeric()) {
        match word {
            "narration" | "narrator" | "storytelling" | "audiobook" | "documentary" => {
                add("narration")
            }
            "podcast" | "interview" | "conversational" => add("conversational"),
            "character" | "animation" | "cartoon" => add("character-voice"),
            "commercial" | "advertisement" => add("advertisement"),
            "lesson" | "tutorial" | "educational" => add("educational"),
            "broadcast" | "entertainment" => add("entertainment"),
            "tiktok" | "youtube" | "vlog" => add("social-media"),
            _ => {}
        }
    }
    tags
}

fn read_design_sample(path: &Path, candidate: Option<u8>) -> Result<DesignReceipt> {
    let file =
        fs::File::open(path).map_err(|_| invalid("Cannot open the Voice Design JSON receipt."))?;
    let raw: DesignReceipt = serde_json::from_reader(BufReader::new(file))
        .map_err(|_| invalid("Invalid Voice Design JSON receipt. Use the output of 'voice design -o candidate.wav --json'."))?;
    let receipt = if let Some(mut list) = raw.candidates {
        if list.is_empty() {
            return Err(invalid("The design receipt contains no candidates."));
        }
        let idx = match candidate.map(usize::from) {
            Some(i) if i >= 1 && i <= list.len() => i - 1,
            Some(_) => {
                return Err(invalid(&format!(
                    "Select --candidate between 1 and {}.",
                    list.len()
                )));
            }
            None if list.len() == 1 => 0,
            None => {
                return Err(invalid(&format!(
                    "This design receipt has {} candidates. Select one with --candidate 1..{}.",
                    list.len(),
                    list.len()
                )));
            }
        };
        let mut selected = list.swap_remove(idx);
        selected.instruction = selected.instruction.or(raw.instruction);
        selected
    } else {
        if candidate.is_some_and(|i| i != 1) {
            return Err(invalid("This design receipt contains only one candidate."));
        }
        raw
    };
    Ok(receipt)
}

fn add_design_sample(form: Form, path: &Path, receipt: DesignReceipt) -> Result<Form> {
    let signature = receipt.signature.filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("The design receipt has no candidate signature. A signed receipt is required to save a designed voice."))?;
    let output = receipt
        .output
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            invalid("The design receipt has no WAV path. Save the preview with -o candidate.wav.")
        })?;
    // Older receipts recorded the path as typed by the caller.
    let sibling = path.parent().unwrap_or(Path::new(".")).join(&output);
    let wav = if sibling.is_file() { sibling } else { output };
    let missing = || {
        invalid(&format!(
            "Cannot read the original design WAV at {}. Restore the file referenced by the receipt.",
            terminal::one_line(&wav.display().to_string())
        ))
    };
    let file = fs::File::open(&wav).map_err(|_| missing())?;
    let size = file.metadata().map_err(|_| missing())?;
    if !size.is_file() || size.len() > 32 * 1024 * 1024 {
        return Err(invalid(
            "Expected the original Voice Design WAV (up to 32 MiB).",
        ));
    }
    let mut audio = Vec::new();
    file.take(size.len() + 1)
        .read_to_end(&mut audio)
        .map_err(|_| missing())?;
    crate::media::validate_wav(&audio).map_err(|_| {
        invalid("Invalid Voice Design WAV. Use the original unmodified preview from the receipt.")
    })?;
    let part = Part::bytes(audio)
        .file_name("candidate.wav")
        .mime_str("audio/wav")?;
    let mut form = form
        .part("voices", part)
        .text("voice_design_signatures", signature);
    if let Some(text) = receipt.text.filter(|s| !s.trim().is_empty()) {
        form = form.text("texts", text);
    }
    Ok(form)
}

fn create_form(args: Create) -> Result<(Workspace, Form)> {
    if args.title.trim().is_empty() {
        return Err(invalid("Supply a nonempty voice title."));
    }
    for group in [&args.texts, &args.signatures] {
        if !group.is_empty()
            && (group.len() != args.audio.len() || group.iter().any(|s| s.trim().is_empty()))
        {
            return Err(invalid(
                "Provide one nonempty transcript or signature for each --audio, in the same order.",
            ));
        }
    }
    if args.no_sample && args.from_design.is_none() && args.signatures.is_empty() {
        return Err(invalid(
            "--no-sample requires --from-design or --signature.",
        ));
    }
    let mut form = Form::new().text("title", args.title);
    let mut description = args.description;
    let mut tags = args.tags;
    if let Some(path) = &args.from_design {
        let mut receipt = read_design_sample(path, args.candidate)?;
        description = description.or_else(|| {
            receipt
                .instruction
                .take()
                .filter(|s| !s.trim().is_empty())
                .or(receipt.instruct.take())
        });
        if tags.is_empty() {
            tags = suggested_tags(receipt.features.as_ref());
        }
        form = add_design_sample(form, path, receipt)?;
    }
    if let Some(value) = description {
        form = form.text("description", value);
    }
    for tag in tags {
        if tag.trim().is_empty() {
            return Err(invalid("Each --tag must be nonempty."));
        }
        form = form.text("tags", tag.trim().to_owned());
    }
    if let Some(path) = args.cover {
        if !fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Err(invalid("Choose a readable, nonempty cover image."));
        }
        form = form
            .file("cover_image", path)
            .map_err(|_| invalid("Cannot open the cover image."))?;
    }
    if args.no_sample {
        form = form.text("generate_sample", "false");
    }
    for file in args.audio {
        if !fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Err(invalid("Each --audio must be a readable, nonempty file."));
        }
        form = form
            .file("voices", file)
            .map_err(|_| invalid("Cannot open the audio sample."))?;
    }
    for text in args.texts {
        form = form.text("texts", text);
    }
    for sig in args.signatures {
        form = form.text("voice_design_signatures", sig);
    }
    Ok((args.target, form))
}

pub(super) fn create(
    args: Create,
    client: &Client,
    issuer: &str,
    json_mode: bool,
) -> Result<Output> {
    let (target, form) = create_form(args)?;
    let request = target.authorize(
        client
            .post(format!("{issuer}/oauth/cli/voices"))
            .multipart(form),
        client,
        auth::USE,
    )?;
    let _loading = terminal::loading("Creating private voice", json_mode);
    let voice: Voice = send_once(
        request,
        "Create voice",
        "Check 'fa voice list --mine' before retrying.",
    )?
    .json()
    .context("Could not read the created voice. Check 'fa voice list --mine' before retrying.")?;
    ensure!(
        valid_id(&voice.id),
        "Invalid created voice ID. Check 'fa voice list --mine' before retrying."
    );
    Ok(Output::new(json!(voice), voice.details()))
}

pub(super) fn update(args: Update, client: &Client, issuer: &str) -> Result<Output> {
    let url = voice_url(issuer, &args.id)?;
    if args.title.is_none() && args.description.is_none()
        || args.title.as_ref().is_some_and(|v| v.trim().is_empty())
    {
        return Err(invalid(
            "Supply a nonempty --title or a --description to update.",
        ));
    }
    let mut fields = serde_json::Map::new();
    if let Some(title) = args.title {
        fields.insert("title".into(), title.into());
    }
    if let Some(desc) = args.description {
        fields.insert("description".into(), desc.into());
    }
    let req = args
        .target
        .authorize(client.patch(url).json(&fields), client, auth::USE)?;
    send_once(
        req,
        "Update voice",
        "Check the voice with 'fa voice get ID --mine'.",
    )?;
    Ok(Output::new(
        json!({"id":args.id,"status":"updated"}),
        format!("Updated voice {}", args.id),
    ))
}

pub(super) fn delete(args: Delete, client: &Client, issuer: &str) -> Result<Output> {
    let url = voice_url(issuer, &args.id)?;
    if !args.yes {
        return Err(invalid(
            "Deleting a voice is permanent. Add --yes to confirm this ID.",
        ));
    }
    let req = args
        .target
        .authorize(client.delete(url), client, auth::USE)?;
    send_once(
        req,
        "Delete voice",
        "Check the voice with 'fa voice get ID --mine'.",
    )?;
    Ok(Output::new(
        json!({"id":args.id,"status":"deleted"}),
        format!("Deleted voice {}", args.id),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Failure;
    use std::thread;
    use tiny_http::{Response as MockResponse, Server};

    const TEST_WAV: &[u8] = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\x12\x34";

    fn parse_create(args: &[&str]) -> Create {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from(
            ["fa", "voice", "create", "--title", "Narrator"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        let crate::Command::Voice {
            action: super::super::Action::Create(args),
        } = cli.command
        else {
            unreachable!()
        };
        args
    }

    #[test]
    fn receipt_import_sends_the_original_wav_signature_and_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let wav = TEST_WAV;
        fs::write(dir.path().join("original.wav"), wav).unwrap();
        let receipt = dir.path().join("design.json");
        fs::write(
            &receipt,
            json!({"output":"original.wav","signature":"signed-sample","text":"original line"})
                .to_string(),
        )
        .unwrap();
        let (_, form) =
            create_form(parse_create(&["--from-design", receipt.to_str().unwrap()])).unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut req = server.recv().unwrap();
            let mut body = Vec::new();
            req.as_reader().read_to_end(&mut body).unwrap();
            assert!(body.windows(wav.len()).any(|part| part == wav));
            let body = String::from_utf8_lossy(&body);
            assert!(body.contains("name=\"voice_design_signatures\"\r\n\r\nsigned-sample"));
            assert!(body.contains("name=\"texts\"\r\n\r\noriginal line"));
            req.respond(MockResponse::empty(200)).unwrap();
        });
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .multipart(form)
            .send()
            .unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn explicit_metadata_and_opt_out_override_the_selected_design() {
        let dir = tempfile::tempdir().unwrap();
        let wav = TEST_WAV;
        fs::write(dir.path().join("voice.wav"), wav).unwrap();
        let receipt = dir.path().join("design.json");
        let cover = dir.path().join("portrait.webp");
        fs::write(&cover, b"cover-data").unwrap();
        fs::write(
            &receipt,
            json!({
                "output":"voice.wav", "signature":"sig", "instruction":"Private design notes",
                "features":{"gender":"male","tone":"warm"}
            })
            .to_string(),
        )
        .unwrap();
        let (_, form) = create_form(parse_create(&[
            "--from-design",
            receipt.to_str().unwrap(),
            "--description",
            "Custom",
            "--cover",
            cover.to_str().unwrap(),
            "--tag",
            "female",
            "--tag",
            "bright",
            "--no-sample",
        ]))
        .unwrap();
        let mut bytes = vec![];
        form.into_reader().read_to_end(&mut bytes).unwrap();
        let body = String::from_utf8_lossy(&bytes);
        for (key, value) in [
            ("description", "Custom"),
            ("tags", "female"),
            ("tags", "bright"),
            ("generate_sample", "false"),
        ] {
            assert!(body.contains(&format!("name=\"{key}\"\r\n\r\n{value}\r\n")));
        }
        assert_eq!(body.matches("name=\"tags\"").count(), 2);
        assert!(!body.contains("Private design notes"));
        assert!(body.contains("name=\"cover_image\"") && body.contains("cover-data"));
    }

    #[test]
    fn unsigned_uploads_keep_their_privacy_defaults_and_validate_input_locally() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("audio.wav");
        fs::write(&file, b"recording").unwrap();
        let path = file.to_str().unwrap();
        let (_, form) = create_form(parse_create(&["--audio", path])).unwrap();
        let mut body = String::new();
        form.into_reader().read_to_string(&mut body).unwrap();
        assert!(!body.contains("generate_sample") && !body.contains("voice_design_signatures"));
        for extra in [
            &["--no-sample"][..],
            &["--tag", "  "],
            &["--cover", dir.path().to_str().unwrap()],
        ] {
            let mut args = vec!["--audio", path];
            args.extend_from_slice(extra);
            assert!(create_form(parse_create(&args)).is_err());
        }
    }

    #[test]
    fn ambiguous_write_is_not_retryable() {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/oauth/cli/voices", server.server_addr());
        let worker = thread::spawn(move || {
            let req = server.recv().unwrap();
            req.respond(MockResponse::empty(503)).unwrap();
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let error =
            send_once(client.post(url), "Create voice", "Check your voice list.").unwrap_err();
        let failure = error.downcast_ref::<Failure>().unwrap();
        assert_eq!(
            (failure.0, failure.1, failure.3),
            ("outcome_unconfirmed", 1, Some(503))
        );
        worker.join().unwrap();
    }

    #[test]
    fn multi_candidate_receipt_requires_candidate_selection_and_imports_selected_wav() {
        let dir = tempfile::tempdir().unwrap();
        let wav1 = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\x11\x11";
        let wav2 = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\x02\0\0\0\x22\x22";
        fs::write(dir.path().join("c-1.wav"), wav1).unwrap();
        fs::write(dir.path().join("c-2.wav"), wav2).unwrap();
        let receipt = dir.path().join("multi.json");
        fs::write(
            &receipt,
            json!({
                "count": 2,
                "instruction": "An audiobook narrator",
                "candidates": [
                    {"index": 1, "output": "c-1.wav", "signature": "sig-1", "text": "one", "features": {"gender":"male"}},
                    {"index": 2, "output": "c-2.wav", "signature": "sig-2", "text": "two",
                     "features":{"gender":"female","age":"middle_aged","tone":"Warm, smooth","emotion":"warm","description":"A documentary narrator"}}
                ]
            })
            .to_string(),
        )
        .unwrap();
        assert!(read_design_sample(&receipt, None).is_err());
        let (_, form) = create_form(parse_create(&[
            "--from-design",
            receipt.to_str().unwrap(),
            "--candidate",
            "2",
        ]))
        .unwrap();
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let worker = thread::spawn(move || {
            let mut req = server.recv().unwrap();
            let mut body = Vec::new();
            req.as_reader().read_to_end(&mut body).unwrap();
            assert!(body.windows(wav2.len()).any(|part| part == wav2));
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains("sig-2") && text.contains("two"));
            assert!(text.contains("name=\"description\"\r\n\r\nAn audiobook narrator"));
            for tag in ["female", "middle-aged", "warm", "smooth", "narration"] {
                assert!(text.contains(&format!("name=\"tags\"\r\n\r\n{tag}\r\n")));
            }
            assert_eq!(text.matches("name=\"tags\"").count(), 5);
            assert!(!text.contains("generate_sample") && !text.contains("sig-1"));
            req.respond(MockResponse::empty(200)).unwrap();
        });
        Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(url)
            .multipart(form)
            .send()
            .unwrap();
        worker.join().unwrap();
    }
}
