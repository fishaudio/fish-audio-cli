//! Local, per-user preferences. A project cannot opt the user in, and a
//! package-owned binary must never be replaced by the standalone updater.
use super::{DEFAULT_RELEASE_BASE_URL, SemVer};
use crate::{Output, auth, failure};
use anyhow::{Context, Result};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{env, fs, io::ErrorKind, path::Path};
use tempfile::NamedTempFile;

const FILE: &str = "update-policy.json";
const DEFAULT_MARKER: &str = ".fishaudio-notify";

#[derive(Debug, Subcommand)]
pub(super) enum Action {
    /// Show or set your background update preference. Never downloads or installs a release
    #[command(after_help = "Examples:
  fa update policy --json   Inspect the effective setting and its source
  fa update policy notify   Check daily after successful interactive API calls
  fa update policy off      Disable background checks

The preference applies to both fa and fishaudio for this user. FISHAUDIO_UPDATE_CHECK=0 or 1 overrides it for the process. CI, pipes, JSON and offline commands skip checks. Explicit fa update --check still works.")]
    Policy {
        /// Omit to inspect the policy. A notice never installs software
        #[arg(value_enum)]
        mode: Option<Mode>,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Notify,
    Off,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Channel {
    Standalone,
    Homebrew,
    Apt,
}

impl Channel {
    pub(super) fn detect(program: &Path) -> Self {
        if let Some(prefix) = program.parent().and_then(Path::parent) {
            let share = prefix.join("share/fishaudio");
            if share.join("homebrew").is_file() {
                return Self::Homebrew;
            }
            if share.join("apt").is_file() {
                return Self::Apt;
            }
        }
        Self::Standalone
    }

    pub(super) fn base_url(self) -> &'static str {
        match self {
            Self::Standalone => DEFAULT_RELEASE_BASE_URL,
            Self::Homebrew => {
                "https://raw.githubusercontent.com/fishaudio/homebrew-tap/main/updates/fishaudio"
            }
            Self::Apt => "https://fishaudio.github.io/apt/updates/fishaudio",
        }
    }

    pub(super) fn upgrade_command(self) -> Option<&'static str> {
        match self {
            Self::Standalone => None,
            Self::Homebrew => Some("brew upgrade fishaudio/tap/fishaudio"),
            Self::Apt => Some("sudo apt update && sudo apt install --only-upgrade fishaudio"),
        }
    }

    pub(super) fn package_version(self, body: &str, target: &str) -> Result<SemVer> {
        #[derive(Deserialize)]
        struct Feed {
            channel: Channel,
            targets: Vec<String>,
            version: String,
        }
        let version = serde_json::from_str::<Feed>(body)
            .ok()
            .filter(|feed| feed.channel == self && feed.targets.iter().any(|t| t == target))
            .and_then(|feed| SemVer::parse(&feed.version).ok())
            .filter(|v| v.pre.is_none());
        version.ok_or_else(|| failure("release_unavailable", 1, "No verified stable package for this channel and platform. Check your package manager."))
    }
}

fn preference() -> Result<Option<Mode>> {
    let dir = auth::data_dir()?;
    let path = dir.join(FILE);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_file() && meta.len() < 1024 => (),
        _ => {
            return Err(failure(
                "invalid_update_policy",
                2,
                "Cannot read update-policy.json. Run 'fa update policy off' to reset it.",
            ));
        }
    }
    auth::ensure_private_dir(&dir)?;
    serde_json::from_slice(&fs::read(path)?)
        .map(Some)
        .map_err(|_| {
            failure(
                "invalid_update_policy",
                2,
                "Invalid update-policy.json. Run 'fa update policy off' to reset it.",
            )
        })
}

fn effective(program: &Path, channel: Channel, saved: Option<Mode>) -> (Mode, &'static str) {
    if let Some(value) = env::var_os("FISHAUDIO_UPDATE_CHECK") {
        let mode = if value == "1" {
            Mode::Notify
        } else {
            Mode::Off
        };
        return (mode, "environment");
    }
    if let Some(mode) = saved {
        return (mode, "user");
    }
    // Only a fresh install from the official script writes this marker.
    // A previous install, copied binary or package upgrade is ambiguous.
    if channel == Channel::Standalone
        && env::var_os("FISHAUDIO_RELEASE_BASE_URL").is_none()
        && fs::symlink_metadata(program.with_file_name(DEFAULT_MARKER))
            .is_ok_and(|m| m.is_file() && m.len() == 0)
    {
        return (Mode::Notify, "installer");
    }
    (Mode::Off, "default")
}

pub(super) fn enabled(program: &Path, channel: Channel) -> Result<bool> {
    let saved = if env::var_os("FISHAUDIO_UPDATE_CHECK").is_some() {
        None
    } else {
        preference()?
    };
    Ok(effective(program, channel, saved).0 == Mode::Notify)
}

pub(super) fn execute(program: &Path, channel: Channel, mode: Option<Mode>) -> Result<Output> {
    if let Some(value) = mode {
        let dir = auth::data_dir()?;
        auth::ensure_private_dir(&dir)?;
        let mut temp = NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut temp, &value)?;
        temp.persist(dir.join(FILE))
            .context("Cannot save the update preference")?;
    }
    let saved = preference()?;
    let (effective, source) = effective(program, channel, saved);
    let command = channel.upgrade_command().unwrap_or("fa update");
    let data = json!({
        "effective": effective, "configured": saved, "source": source,
        "channel": channel, "upgrade_command": command, "auto_install": false,
    });
    let label = |m| match m {
        Mode::Notify => "notify",
        Mode::Off => "off",
    };
    let mut human = format!(
        "Update notices: {} ({source})\nUpgrade manually with `{command}`.",
        label(effective)
    );
    if source == "environment" {
        human.push_str(&format!(
            "\nFISHAUDIO_UPDATE_CHECK overrides your saved preference ({}).",
            saved.map(label).unwrap_or("unset")
        ));
    }
    Ok(Output::new(data, human))
}
