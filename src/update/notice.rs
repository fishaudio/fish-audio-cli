//! Best-effort release checks. The foreground only reads local state, reserves
//! a refresh, or claims a single notice. Only a detached worker uses the network.
use super::{
    BUILD_TARGET, CURRENT_VERSION, Channel, ReleaseBase, SemVer, fetch_latest_version, policy,
    resolve_install_paths,
};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;

static ONLINE: AtomicBool = AtomicBool::new(false);
const DAY: u64 = 86400;
const RETRY: u64 = 6 * 3600;
const WORKER: &str = "--internal-refresh-notice";
const RESERVATION: &str = "FISHAUDIO_UPDATE_RESERVATION";

pub(crate) fn record_response() {
    ONLINE.store(true, Ordering::Relaxed);
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    attempted_at: u64,
    next_check: u64,
    latest: Option<String>,
    notified: Option<String>,
}

enum Action {
    Skip,
    Refresh,
    Notify(SemVer),
}

impl State {
    fn plan(&mut self, now: u64, current: &SemVer) -> Action {
        // A future timestamp (clock rollback) must not suppress checks indefinitely.
        if self.attempted_at > now || self.next_check <= now || self.next_check - now > DAY {
            // Reserve before spawning. Even an interrupted worker backs off.
            self.attempted_at = now;
            self.next_check = now + RETRY + rand::thread_rng().gen_range(0..=900);
            self.latest = None;
            return Action::Refresh;
        }
        if let Some(raw) = &self.latest
            && self.notified.as_ref() != Some(raw)
            && let Ok(latest) = SemVer::parse(raw)
            && latest.pre.is_none()
            && latest > *current
        {
            self.notified = Some(raw.clone());
            return Action::Notify(latest);
        }
        Action::Skip
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn cache_dir() -> Result<PathBuf> {
    if let Some(config) = env::var_os("FISHAUDIO_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Ok(std::path::absolute(config)?.join("updates"));
    }
    Ok(dirs::cache_dir()
        .context("No user cache")?
        .join("fishaudio/updates"))
}

struct Cache {
    file: PathBuf,
    _lock: File,
}

impl Cache {
    fn try_open(dir: &Path, program: &Path, base: &ReleaseBase) -> Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
        let meta = fs::symlink_metadata(dir)?;
        ensure!(meta.is_dir(), "Invalid cache directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o022 == 0,
                "Shared cache directory"
            );
        }
        // Never persist the mirror URL or the user's installation path.
        let key = Sha256::new()
            .chain_update(BUILD_TARGET)
            .chain_update([0])
            .chain_update(program.as_os_str().as_encoded_bytes())
            .chain_update([0])
            .chain_update(base.channel.base_url())
            .chain_update([0])
            .chain_update(&base.url)
            .finalize();
        let file = dir.join(format!("{key:x}.json"));
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let lock = opts.open(file.with_extension("lock"))?;
        ensure!(lock.metadata()?.is_file(), "Invalid cache lock");
        lock.try_lock_exclusive()?;
        Ok(Self { file, _lock: lock })
    }

    fn read(&self) -> State {
        if fs::symlink_metadata(&self.file).is_ok_and(|m| m.is_file() && m.len() < 4096)
            && let Ok(data) = fs::read(&self.file)
            && let Ok(state) = serde_json::from_slice(&data)
        {
            return state;
        }
        State::default()
    }

    fn write(&self, state: &State) -> Result<()> {
        let mut tmp = NamedTempFile::new_in(self.file.parent().context("No cache directory")?)?;
        serde_json::to_writer(&mut tmp, state)?;
        tmp.persist(&self.file)?;
        Ok(())
    }
}

pub(crate) fn after_success() {
    if ONLINE.load(Ordering::Relaxed)
        && io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && env::var_os("CI").is_none()
        && env::var_os("TERM").is_none_or(|v| v != "dumb")
    {
        let _ = consider();
    }
}

fn consider() -> Result<()> {
    let current = SemVer::parse(CURRENT_VERSION)?;
    let program = resolve_install_paths(&env::current_exe()?)?.program;
    let channel = Channel::detect(&program);
    if !policy::enabled(&program, channel)? {
        return Ok(());
    }
    let base = ReleaseBase::resolve(None, channel)?;
    let dir = cache_dir()?;
    let cache = Cache::try_open(&dir, &program, &base)?;
    let mut state = cache.read();
    match state.plan(now(), &current) {
        Action::Skip => (),
        Action::Notify(latest) => {
            cache.write(&state)?;
            let command = channel.upgrade_command().unwrap_or("fa update");
            writeln!(
                io::stderr().lock(),
                "Fish Audio CLI {current} → {latest} available. Run `{command}`."
            )?;
        }
        Action::Refresh => {
            cache.write(&state)?;
            drop(cache);
            spawn(&dir, state.attempted_at)?;
        }
    }
    Ok(())
}

fn spawn(dir: &Path, attempted_at: u64) -> Result<()> {
    let mut child = Command::new(env::current_exe()?);
    child
        .arg(WORKER)
        .env_clear()
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env(RESERVATION, attempted_at.to_string());
    // Carry only transport settings. No Fish credentials or business command arguments.
    for name in [
        "SYSTEMROOT",
        "FISHAUDIO_RELEASE_BASE_URL",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ] {
        if let Some(value) = env::var_os(name) {
            child.env(name, value);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        child.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        child.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    // The CLI exits immediately. Waiting would block short commands on the network.
    child.spawn()?;
    Ok(())
}

pub(crate) fn run_worker(argv: &[OsString]) -> bool {
    if argv.len() != 2 || argv[1] != WORKER || env::var_os(RESERVATION).is_none() {
        return false;
    }
    let _ = refresh();
    true
}

fn refresh() -> Result<()> {
    let attempted_at: u64 = env::var(RESERVATION)?.parse()?;
    let program = resolve_install_paths(&env::current_exe()?)?.program;
    let base = ReleaseBase::resolve(None, Channel::detect(&program))?;
    // A foreground reader can briefly take the lock between reservation and
    // launch. Only the worker may wait for it, and only for a bounded time.
    let dir = env::current_dir()?;
    let mut cache = Cache::try_open(&dir, &program, &base);
    for _ in 0..5 {
        if cache.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
        cache = Cache::try_open(&dir, &program, &base);
    }
    let cache = cache?;
    let mut state = cache.read();
    ensure!(
        state.attempted_at == attempted_at && state.latest.is_none(),
        "No pending check"
    );
    let version = fetch_latest_version(&base, Duration::from_secs(3))?;
    ensure!(version.pre.is_none(), "Expected a stable release");
    state.latest = Some(version.to_string());
    state.next_check = now() + DAY;
    cache.write(&state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_has_its_own_lifetime_across_refreshes() {
        let current = SemVer::parse("1.0.0").unwrap();
        let mut state = State::default();
        assert!(matches!(state.plan(1, &current), Action::Refresh));
        assert!((RETRY..=RETRY + 900).contains(&(state.next_check - 1)));
        assert!(matches!(state.plan(RETRY, &current), Action::Skip));
        state.latest = Some("1.1.0".into());
        state.next_check = 1 + DAY;
        assert!(matches!(state.plan(2, &current), Action::Notify(_)));
        assert!(matches!(state.plan(DAY, &current), Action::Skip));
        assert!(matches!(state.plan(DAY + 1, &current), Action::Refresh));
        assert!(state.latest.is_none());
        state.latest = Some("1.1.0".into());
        assert!(matches!(state.plan(DAY + 2, &current), Action::Skip));
        state.latest = Some("1.2.0".into());
        assert!(matches!(state.plan(DAY + 3, &current), Action::Notify(_)));
        assert!(matches!(state.plan(1, &current), Action::Refresh));
    }

    #[test]
    fn ignore_bad_versions_and_never_offer_a_downgrade() {
        let current = SemVer::parse("1.0.0").unwrap();
        for bad in ["0.9.9", "1.0.0", "2.0.0-rc1", "bad\ninput"] {
            let mut state = State {
                latest: Some(bad.into()),
                next_check: DAY,
                ..Default::default()
            };
            assert!(matches!(state.plan(10, &current), Action::Skip));
        }
    }

    #[test]
    fn independent_feeds_and_installations_share_no_notices() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("cache");
        let bin = Path::new("bin/fishaudio");
        let feed = ReleaseBase::resolve(Some("https://one.example"), Channel::Standalone).unwrap();
        let other = ReleaseBase::resolve(Some("https://two.example"), Channel::Standalone).unwrap();
        let cache = Cache::try_open(&dir, bin, &feed).unwrap();
        assert!(Cache::try_open(&dir, bin, &feed).is_err());
        cache
            .write(&State {
                next_check: 123,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cache.read().next_check, 123);
        assert_eq!(
            Cache::try_open(&dir, bin, &other)
                .unwrap()
                .read()
                .next_check,
            0
        );
        assert_eq!(
            Cache::try_open(&dir, Path::new("other"), &feed)
                .unwrap()
                .read()
                .next_check,
            0
        );
        fs::write(&cache.file, b"{").unwrap();
        assert_eq!(cache.read().next_check, 0);
    }
}
