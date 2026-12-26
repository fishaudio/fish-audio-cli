mod agent;
mod asr;
mod audio;
mod auth;
mod catalog;
mod dictionary;
mod duplex;
mod engines;
mod media;
mod production;
mod socket;
mod terminal;
mod top_up;
mod update;
mod voice;

use anyhow::{Context, Result, anyhow};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    fmt,
    io::{self, Write},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "fishaudio",
    version,
    about = "Use Fish Audio from your terminal",
    after_help = "Getting started:
  fa auth login                         Sign in interactively and select a team
  fa auth key-info --device --json      Inspect the signed-in device key
  fa auth key-info --use-api-key --json  Check the CI key in FISH_API_KEY
  fa billing plan --json                Check the team subscription
  fa billing usage --group-by product   Review daily team API costs in USD
  fa audit list --help                  Read team audit events
  fa auth token mint --help             Issue a single-use credential
  fa auth revoke-exposed --help         Report exposed keys
  fa models                             Find engine IDs for --model
  fa models get s3-pro --json           Inspect an engine and its parameters
  fa voice list --page-size 3 --json    Find speaker IDs for --voice
  fa tts models                         List speech synthesis engines
  fa asr models                         List speech recognition engines
  fa voice create --help                Save a voice from a recording or design
  fa agent call start --help            Place an outbound call
  fa tts --help                         Synthesize, stream, play or export audio
  fa play hello.mp3                     Listen to a local audio file offline
  fa play a.wav --compare b.wav         Switch between two local takes with A and B
  fa doctor audio --play                Test local playback with a short chime
  fa asr --help                         Transcribe recordings or live input
  fa duplex converse --help             Exchange caller audio and reply text
  fa api list --json                    Discover OpenAPI operations
  fa api protocols --json               Discover realtime WebSocket commands
  fa api show POST /v1/tts --json       Inspect credentials and CLI mapping (add --schema for request and response types)
  fa agent --help                       Manage Voice Agents and run CI tests
  fa update --check                     Check for a newer CLI release without installing
  fa update policy                      Inspect or configure background update notices

The examples use fa. If you downloaded the fishaudio binary, run the same commands with fishaudio.
Use --use-api-key on supported commands in CI. Read JSON from stdout and diagnostics from stderr. Exit 0 indicates success. Paid writes and inference may already have started on disconnect; check the result before retrying."
)]
struct Cli {
    #[arg(long, global = true, help = "Write machine-readable JSON")]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage Voice Agents, draft files, deployments, calls and tests
    Agent,
    /// Select the team for this device through browser consent
    Team {
        #[command(subcommand)]
        action: Team,
    },
    /// Manage team pronunciation dictionaries and published versions
    Dictionary(dictionary::Dictionary),
    /// Transcribe a recording or live microphone using the selected team
    Asr(asr::Args),
    /// Stream a full-duplex voice session with your own reply text
    Duplex {
        #[command(subcommand)]
        action: duplex::Action,
    },
    /// Edit recordings with generative audio tools
    Audio {
        #[command(subcommand)]
        action: audio::Action,
    },
    /// List or inspect speech engines for --model (TTS and ASR)
    Models(engines::Catalog),
    /// Find, design, clone and manage speakers for --voice
    #[command(
        after_help = "Use an ID from 'fa voice list' with 'fa tts --voice ID'. Add --mine for workspace voices.
For synthesis or transcription engines, run 'fa models'."
    )]
    Voice {
        #[command(subcommand)]
        action: voice::Action,
    },
    /// Read team audit events and follow pagination cursors
    Audit {
        #[command(subcommand)]
        action: AuditCommand,
    },
    /// Review team API usage, subscription and credit
    Billing {
        #[command(subcommand)]
        action: Billing,
    },
    /// Generate, stream and play speech using team API credit
    Tts(Box<production::Tts>),

    /// Play a local audio file or compare two takes offline
    #[command(after_help = "Examples:
  fa play hello.mp3
  fa play \"voice samples/narration.wav\"
  fa play a.wav --compare b.wav

In a terminal, the Fish Audio preview shows the waveform and playback time.
Comparison starts with A. A/B restarts either take. Space stops or replays.
Enter picks the current file. Esc or Q exits without picking. Ctrl-C cancels.
Comparison requires an interactive terminal without --json. No uploads or synthesis.
Playback uses your default audio output. Press Ctrl-C to stop.")]
    Play {
        /// Path to an audio file, such as an MP3 or WAV
        file: std::path::PathBuf,
        /// Compare with another file (interactive only)
        #[arg(long, value_name = "FILE_B")]
        compare: Option<std::path::PathBuf>,
    },

    /// Diagnose local playback offline without signing in
    Doctor {
        #[command(subcommand)]
        action: media::Doctor,
    },

    /// Sign in to Fish Audio and manage the local session
    Auth {
        #[command(subcommand)]
        action: Auth,
    },
    /// Discover and call operations in the bundled public API catalog
    Api {
        #[command(subcommand)]
        action: Api,
    },
    /// Show the license and third-party notices offline
    Licenses,
    /// Check for new CLI releases or update this installation in place
    #[command(visible_alias = "self-update")]
    Update(update::Args),
}

#[derive(Subcommand)]
enum Team {
    /// Choose a team in the browser; the new grant replaces the current selection
    Switch {
        #[arg(long)]
        read_only: bool,
    },
    /// Show the selected team
    Current,
}

#[derive(Subcommand)]
enum Billing {
    /// Show the current subscription package and billing cycle
    Plan(catalog::WalletPlan),
    /// Show daily API usage and costs across all keys in the team
    Usage(catalog::Usage),
    /// Create a one-time payment link or check a previous top-up
    TopUp(top_up::Args),
    /// Show available API credit in USD
    Balance {
        /// Use the team's FISH_API_KEY for this request
        #[arg(long)]
        use_api_key: bool,
    },
}

#[derive(Subcommand)]
enum Auth {
    /// Report exposed API keys for permanent revocation
    RevokeExposed(catalog::Revoke),
    /// Issue short-lived single-use credentials for clients
    Token {
        #[command(subcommand)]
        action: TokenCommand,
    },
    /// Open the Fish Audio consent page in your browser
    Login {
        /// Request read-only access to the selected team
        #[arg(long)]
        read_only: bool,
    },
    /// Inspect key permissions, team and the Agent creation workspace when available
    KeyInfo {
        /// Inspect the signed-in device key
        #[arg(long, conflicts_with = "use_api_key")]
        device: bool,
        /// Inspect FISH_API_KEY (the default for this diagnostic)
        #[arg(long)]
        use_api_key: bool,
    },
    /// Read your signed-in account and selected team
    Status,
    /// Remove the credentials on this device
    Logout,
}

#[derive(Subcommand)]
enum AuditCommand {
    /// List audit events (owner/admin key with audit_log:read)
    List(catalog::Audit),
}
#[derive(Subcommand)]
enum TokenCommand {
    /// Mint a single-use token with a scoped parent key and tokens:mint
    Mint(catalog::Mint),
}

#[derive(Subcommand)]
enum Api {
    /// Call a catalog operation, or discover its dedicated command
    Call(catalog::Call),
    /// List native WebSocket endpoints with commands and required credentials
    Protocols,
    /// List operation methods and paths
    List,
    /// Show one operation, for example: api show POST /v1/tts
    Show {
        method: String,
        path: String,
        /// Show public API request and response schemas with their referenced types
        #[arg(long)]
        schema: bool,
    },
}

#[derive(Debug, Default)]
struct FailureDetails {
    issues: Vec<auth::ValidationIssue>,
    reasons: Vec<&'static str>,
    next_action: Option<String>,
    retry_after: Option<String>,
    knowledge_source_id: Option<String>,
    voice_id: Option<String>,
}

#[derive(Debug)]
struct Failure(
    &'static str,
    u8,
    String,
    Option<u16>,
    Option<String>,
    Option<String>,
    FailureDetails,
);
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.2)
    }
}
impl std::error::Error for Failure {}
fn failure(code: &'static str, exit: u8, message: &str) -> anyhow::Error {
    anyhow!(Failure(
        code,
        exit,
        message.into(),
        None,
        None,
        None,
        FailureDetails::default()
    ))
}

pub(crate) fn failure_with_meta(
    code: &'static str,
    exit: u8,
    message: String,
    status: Option<u16>,
    request_id: Option<String>,
    upstream_code: Option<String>,
) -> anyhow::Error {
    anyhow!(Failure(
        code,
        exit,
        message,
        status,
        request_id,
        upstream_code,
        FailureDetails::default()
    ))
}

pub(crate) fn sanitize_diagnostic(raw: &str) -> String {
    let mut redacted = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        let next = ["sk-fish-", "ek-fish-"]
            .into_iter()
            .filter_map(|prefix| rest.find(prefix).map(|pos| (pos, prefix.len())))
            .min_by_key(|(pos, _)| *pos);
        match next {
            Some((pos, prefix_len)) => {
                redacted.push_str(&rest[..pos]);
                let after = &rest[pos + prefix_len..];
                let token_len = after
                    .bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    .count();
                if token_len > 0 {
                    redacted.push_str("[redacted]");
                    rest = &after[token_len..];
                } else {
                    redacted.push_str(&rest[pos..pos + prefix_len]);
                    rest = after;
                }
            }
            None => {
                redacted.push_str(rest);
                break;
            }
        }
    }
    terminal::fit(&terminal::one_line(&redacted), 400)
}

pub(crate) fn read_json(path: &str) -> Result<Value> {
    if path == "-" {
        return Ok(serde_json::from_reader(io::stdin().lock())?);
    }
    Ok(serde_json::from_reader(
        std::fs::File::open(path).with_context(|| format!("Cannot open {path}"))?,
    )?)
}

struct Output {
    exit: u8,
    data: Value,
    human: String,
}
impl Output {
    fn new(data: Value, human: String) -> Self {
        Self {
            data,
            human,
            exit: 0,
        }
    }
}

#[cfg(unix)]
static PROCESS_UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

#[cfg(unix)]
fn init_umask() {
    PROCESS_UMASK.get_or_init(|| unsafe {
        let mask = libc::umask(0o022);
        libc::umask(mask);
        u32::from(mask)
    });
}

pub(crate) fn persist_output(
    staged: tempfile::NamedTempFile,
    dest: &std::path::Path,
    replace: bool,
) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mask = PROCESS_UMASK.get().copied().unwrap_or(0o022);
        let mode = 0o666 & !mask;
        staged
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    if replace {
        staged.persist(dest)?;
    } else {
        staged.persist_noclobber(dest)?;
    }
    Ok(())
}

pub fn run() -> ExitCode {
    #[cfg(unix)]
    init_umask();
    let argv: Vec<_> = std::env::args_os().collect();
    if update::notice::run_worker(&argv) {
        return ExitCode::SUCCESS;
    }
    let machine_errors = argv
        .iter()
        .take_while(|s| *s != "--")
        .any(|s| s == "--json" || s == "--jsonl");
    if argv
        .iter()
        .skip(1)
        .find(|arg| *arg != "--json")
        .is_some_and(|arg| arg == "model")
    {
        let error = failure(
            "unknown_command",
            2,
            "Use 'fa voice' to manage speakers (list, get, create, wait, update, delete, design). Use 'fa models' to list speech engines.",
        );
        eprintln!("{}", format_failure(&error, machine_errors).1);
        return ExitCode::from(2);
    }
    let matches = match Cli::command()
        .mut_subcommand("agent", agent::commands)
        .try_get_matches_from(argv)
    {
        Ok(matches) => matches,
        Err(error) if error.use_stderr() && machine_errors => {
            eprintln!(
                "{}",
                json!({"error":{"code":"invalid_input","message":error.to_string(),"http_status":null,"retryable":false}})
            );
            return ExitCode::from(2);
        }
        Err(error) => error.exit(),
    };
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let json_errors = cli.json
        || matches!(&cli.command, Command::Duplex{action:duplex::Action::Converse(args)} if args.jsonl)
        || matches!(&cli.command,Command::Asr(args) if args.jsonl);
    let show_update_notice = !json_errors
        && !matches!(
            &cli.command,
            Command::Licenses
                | Command::Update(_)
                | Command::Play { .. }
                | Command::Doctor { .. }
                | Command::Auth {
                    action: Auth::Login { .. } | Auth::Logout
                }
                | Command::Team {
                    action: Team::Switch { .. }
                }
        )
        && !matches!(&cli.command, Command::Tts(args) if args.raw_stdout());
    let result: Result<Option<Output>> = match cli.command {
        Command::Audit {
            action: AuditCommand::List(args),
        } => args.execute().map(Some),
        Command::Billing {
            action: Billing::Usage(args),
        } => args.execute().map(Some),
        Command::Billing {
            action: Billing::Plan(args),
        } => args.execute().map(Some),
        Command::Agent => agent::execute(matches.subcommand_matches("agent").unwrap()).map(Some),
        Command::Team { action } => auth::execute(match action {
            Team::Switch { read_only } => Auth::Login { read_only },
            Team::Current => Auth::Status,
        })
        .map(Some),
        Command::Billing {
            action: Billing::Balance { use_api_key },
        } => production::balance(use_api_key).map(Some),
        Command::Billing {
            action: Billing::TopUp(args),
        } => top_up::execute(args, cli.json).map(Some),
        Command::Dictionary(args) => dictionary::execute(args, cli.json).map(Some),
        Command::Models(args) => args.execute().map(Some),
        Command::Asr(args) => asr::execute(args, cli.json),
        Command::Duplex { action } => duplex::execute(action),
        Command::Audio { action } => audio::execute(action, cli.json).map(Some),
        Command::Voice { action } => voice::execute(action, cli.json).map(Some),
        Command::Tts(args) => production::tts(*args, cli.json),
        Command::Play {
            file,
            compare: Some(other),
        } => media::compare(&file, &other, cli.json),
        Command::Play {
            file,
            compare: None,
        } => media::play_local(&file, cli.json),
        Command::Doctor { action } => action.execute().map(Some),
        Command::Api { action } => catalog::execute(action).map(Some),
        Command::Licenses => {
            let license = include_str!("../LICENSE");
            let notices = include_str!("../THIRD_PARTY_NOTICES.txt");
            Ok(Some(Output::new(
                serde_json::json!({"license": license, "third_party": notices}),
                format!("{license}\n{notices}"),
            )))
        }
        Command::Update(args) => update::execute(args, cli.json).map(Some),
        Command::Auth {
            action: Auth::Token { .. },
        } if !cli.json => Err(failure(
            "invalid_input",
            2,
            "Use --json to receive the token on stdout. Direct it to the intended client.",
        )),
        Command::Auth { action } => auth::execute(action).map(Some),
    };
    let exit = match result {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(output)) => {
            let line = if cli.json {
                output.data.to_string()
            } else {
                output.human
            };
            match writeln!(io::stdout().lock(), "{line}") {
                Ok(()) => ExitCode::from(output.exit),
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::from(output.exit),
                Err(_) => ExitCode::FAILURE,
            }
        }
        Err(error) => {
            let (exit, message) = format_failure(&error, json_errors);
            eprintln!("{message}");
            ExitCode::from(exit)
        }
    };
    if exit == ExitCode::SUCCESS && show_update_notice {
        update::notice::after_success();
    }
    exit
}

fn format_failure(error: &anyhow::Error, json_errors: bool) -> (u8, String) {
    let failure = error.downcast_ref::<Failure>();
    let exit = failure.map_or(1, |e| e.1);
    let issues = failure.map_or(&[][..], |e| e.6.issues.as_slice());
    if json_errors {
        let mut err = json!({
            "code": failure.map_or("cli_error", |e| e.0),
            "message": error.to_string(),
            "http_status": failure.and_then(|e| e.3),
            "retryable": exit == 5,
        });
        if let Some(id) = failure.and_then(|e| e.4.as_ref()) {
            err["request_id"] = json!(id);
        }
        if let Some(code) = failure.and_then(|e| e.5.as_ref()) {
            err["upstream_code"] = json!(code);
        }
        if let Some(details) = failure.map(|e| &e.6) {
            if !details.reasons.is_empty() {
                err["reasons"] = json!(details.reasons);
            }
            if let Some(action) = &details.next_action {
                err["next_action"] = json!(action);
            }
        }
        if let Some(id) = failure.and_then(|e| e.6.voice_id.as_ref()) {
            err["voice_id"] = json!(id);
        }
        if let Some(id) = failure.and_then(|e| e.6.knowledge_source_id.as_ref()) {
            err["knowledge_source_id"] = json!(id);
        }
        if let Some(delay) = failure.and_then(|e| e.6.retry_after.as_ref()) {
            // Retry-After can be a delay or an HTTP date. It is not permission to replay a write.
            err["retry_after"] = json!(delay);
        }
        if !issues.is_empty() {
            err["errors"] = json!(issues);
        }
        (exit, json!({"error":err}).to_string())
    } else {
        let mut message = error.to_string();
        for issue in issues {
            message.push_str("\n  - ");
            message.push_str(&issue.to_string());
        }
        (exit, message)
    }
}

fn parse_id(s: &str) -> Result<String, String> {
    valid_id(s)
        .then(|| s.to_ascii_lowercase())
        .ok_or_else(|| "expected a 32-character hexadecimal ID".into())
}

fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
fn assert_api_agent(request: &tiny_http::Request) {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    };
    let expected = format!(
        "fish-audio-cli/{} ({}; {})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        arch
    );
    let agents: Vec<_> = request
        .headers()
        .iter()
        .filter(|h| h.field.equiv("User-Agent"))
        .map(|h| h.value.as_str())
        .collect();
    assert_eq!(agents, [expected.as_str()]);
}
