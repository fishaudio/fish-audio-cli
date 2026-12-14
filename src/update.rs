use super::{Output, failure, failure_with_meta};
use anyhow::{Context, Result, anyhow, bail};
use clap::Args as ClapArgs;
use flate2::read::{DeflateDecoder, GzDecoder};
use reqwest::{
    StatusCode,
    blocking::Client,
    header::{ACCEPT, LOCATION, USER_AGENT},
    redirect::Policy,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    collections::BTreeMap,
    fmt, fs,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tempfile::NamedTempFile;
use url::Url;

pub(crate) const DEFAULT_RELEASE_BASE_URL: &str =
    "https://github.com/fishaudio/fish-audio-cli/releases";
const DEFAULT_GITHUB_API_LATEST_URL: &str =
    "https://api.github.com/repos/fishaudio/fish-audio-cli/releases/latest";
pub(crate) const BUILD_TARGET: &str = env!("FISHAUDIO_BUILD_TARGET");
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_CHECKSUMS_BYTES: u64 = 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;
const PASSIVE_CACHE_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(ClapArgs, Debug)]
pub(crate) struct Args {
    /// Only check whether a newer release is available without modifying files
    #[arg(long)]
    pub(crate) check: bool,
    /// Install a specific release version (for example: 0.1.0 or v0.1.0)
    #[arg(long, value_name = "VERSION")]
    pub(crate) version: Option<String>,
    /// Reinstall even when already on the target version, or allow downgrading
    #[arg(long)]
    pub(crate) force: bool,
    /// Accept the update non-interactively (useful in scripts and CI)
    #[arg(short = 'y', long)]
    pub(crate) yes: bool,
    /// Override the release feed base URL (defaults to FISHAUDIO_RELEASE_BASE_URL or GitHub Releases)
    #[arg(long, value_name = "URL")]
    pub(crate) base_url: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct SemVer {
    pub(crate) major: u64,
    pub(crate) minor: u64,
    pub(crate) patch: u64,
    pub(crate) pre: Option<String>,
}

impl SemVer {
    pub(crate) fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
        if stripped.is_empty()
            || stripped.contains("..")
            || !stripped
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            bail!("Invalid release version '{raw}'. Expected semantic version like 0.1.0.");
        }
        let (core, pre) = match stripped.split_once('-') {
            Some((core, pre)) => {
                if pre.is_empty() || pre.split('.').any(|part| part.is_empty()) {
                    bail!("Invalid release version '{raw}'. Expected semantic version like 0.1.0.");
                }
                (core, Some(pre.to_string()))
            }
            None => (stripped, None),
        };
        let mut parts = core.split('.');
        let (Some(maj), Some(min), Some(pat), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("Invalid release version '{raw}'. Expected semantic version like 0.1.0.");
        };
        let parse_num = |s: &str| -> Result<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                bail!("Invalid release version '{raw}'. Expected semantic version like 0.1.0.");
            }
            s.parse::<u64>()
                .with_context(|| format!("Invalid numeric component in version '{raw}'."))
        };
        Ok(Self {
            major: parse_num(maj)?,
            minor: parse_num(min)?,
            patch: parse_num(pat)?,
            pre,
        })
    }

    pub(crate) fn tag(&self) -> String {
        format!("v{self}")
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    for (pa, pb) in a.split('.').zip(b.split('.')) {
        let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
            (Ok(na), Ok(nb)) => na.cmp(&nb),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => pa.cmp(pb),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.split('.').count().cmp(&b.split('.').count())
}

#[derive(Debug, Clone)]
struct ReleaseBase {
    url: String,
    is_default_github: bool,
}

impl ReleaseBase {
    fn resolve(arg: Option<&str>) -> Result<Self> {
        let env_val = std::env::var("FISHAUDIO_RELEASE_BASE_URL").ok();
        let raw = arg
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| env_val.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or(DEFAULT_RELEASE_BASE_URL);
        let trimmed = raw.trim_end_matches('/');
        let parsed = Url::parse(trimmed).map_err(|e| {
            failure(
                "invalid_input",
                2,
                &format!("Invalid release base URL '{trimmed}': {e}"),
            )
        })?;
        validate_release_url(&parsed)?;
        Ok(Self {
            url: trimmed.to_string(),
            is_default_github: trimmed == DEFAULT_RELEASE_BASE_URL,
        })
    }

    fn download_url(&self, version: &SemVer, file: &str) -> String {
        format!("{}/download/{}/{file}", self.url, version.tag())
    }
}

fn validate_release_url(url: &Url) -> Result<()> {
    match url.scheme() {
        "https" => Ok(()),
        "http" => {
            let allow_insecure =
                std::env::var_os("FISHAUDIO_ALLOW_INSECURE_HTTP").is_some_and(|v| v == "1");
            let host = url.host_str().unwrap_or("");
            let is_loopback = matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]");
            if is_loopback || allow_insecure {
                Ok(())
            } else {
                Err(failure(
                    "invalid_input",
                    2,
                    "Release base URL must use https:// (http:// is only allowed for loopback hosts or with FISHAUDIO_ALLOW_INSECURE_HTTP=1).",
                ))
            }
        }
        other => Err(failure(
            "invalid_input",
            2,
            &format!("Unsupported release base URL scheme '{other}'. Expected https://."),
        )),
    }
}

fn http_client(timeout: Duration, redirects: Policy) -> Result<Client> {
    Client::builder()
        .redirect(redirects)
        .connect_timeout(Duration::from_secs(10).min(timeout))
        .timeout(timeout)
        .user_agent(format!("fish-audio-cli/{CURRENT_VERSION}"))
        .build()
        .context("Failed to initialize HTTP client for release check.")
}

fn candidate_asset_names(version: &SemVer, target: &str) -> Vec<String> {
    let tag = version.tag();
    if target.contains("windows") {
        let mut names = vec![format!("fishaudio-{tag}-{target}.zip")];
        if target == "x86_64-pc-windows-msvc" {
            names.push(format!("fishaudio-{tag}-x86_64-pc-windows-gnu.zip"));
        } else if target == "x86_64-pc-windows-gnu" {
            names.push(format!("fishaudio-{tag}-x86_64-pc-windows-msvc.zip"));
        }
        names
    } else {
        vec![format!("fishaudio-{tag}-{target}.tar.gz")]
    }
}

fn expected_binary_name(target: &str) -> &'static str {
    if target.contains("windows") {
        "fishaudio.exe"
    } else {
        "fishaudio"
    }
}

fn release_unavailable_err(base_url: &str, status: Option<u16>, detail: &str) -> anyhow::Error {
    let status_note = status.map(|s| format!(" (HTTP {s})")).unwrap_or_default();
    failure_with_meta(
        "release_unavailable",
        1,
        format!(
            "No published CLI release found at {base_url}{status_note}. {detail} Set FISHAUDIO_RELEASE_BASE_URL to use a mirror or local release feed."
        ),
        status,
        None,
        None,
    )
}

fn parse_version_from_json(body: &str) -> Result<SemVer> {
    let value: Value =
        serde_json::from_str(body).context("Release metadata response was not valid JSON.")?;
    for key in ["tag_name", "tag", "version"] {
        if let Some(raw) = value.get(key).and_then(Value::as_str) {
            return SemVer::parse(raw);
        }
    }
    bail!("Release metadata JSON did not include 'tag_name', 'tag', or 'version'.")
}

fn parse_version_from_location(location: &str) -> Result<SemVer> {
    let last = location
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .ok_or_else(|| anyhow!("Missing tag segment in redirect location '{location}'."))?;
    SemVer::parse(last)
}

fn fetch_latest_version(base: &ReleaseBase, timeout: Duration) -> Result<SemVer> {
    let client = http_client(timeout, Policy::limited(5))?;
    let no_redirect = http_client(timeout, Policy::none())?;

    if base.is_default_github {
        let resp = client
            .get(DEFAULT_GITHUB_API_LATEST_URL)
            .header(ACCEPT, "application/vnd.github+json")
            .header(USER_AGENT, format!("fish-audio-cli/{CURRENT_VERSION}"))
            .send()
            .map_err(|e| {
                failure_with_meta(
                    "network_error",
                    5,
                    format!("Failed to check latest release on GitHub: {e}"),
                    None,
                    None,
                    None,
                )
            })?;
        match resp.status() {
            s if s.is_success() => {
                let text = read_capped_text(resp, MAX_CHECKSUMS_BYTES)?;
                return parse_version_from_json(&text);
            }
            StatusCode::NOT_FOUND => {
                return Err(release_unavailable_err(
                    &base.url,
                    Some(404),
                    "No GitHub Release has been published yet.",
                ));
            }
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                let latest_url = format!("{}/latest", base.url);
                let redir = no_redirect.get(&latest_url).send().map_err(|e| {
                    failure_with_meta(
                        "network_error",
                        5,
                        format!("Failed to query GitHub releases redirect: {e}"),
                        None,
                        None,
                        None,
                    )
                })?;
                if redir.status().is_redirection()
                    && let Some(loc) = redir.headers().get(LOCATION).and_then(|v| v.to_str().ok())
                {
                    return parse_version_from_location(loc);
                }
                if redir.status() == StatusCode::NOT_FOUND {
                    return Err(release_unavailable_err(
                        &base.url,
                        Some(404),
                        "No GitHub Release has been published yet.",
                    ));
                }
                return Err(failure_with_meta(
                    "release_unavailable",
                    5,
                    format!(
                        "GitHub release check failed (HTTP {}).",
                        redir.status().as_u16()
                    ),
                    Some(redir.status().as_u16()),
                    None,
                    None,
                ));
            }
            other => {
                return Err(failure_with_meta(
                    "release_unavailable",
                    if other.is_server_error() { 5 } else { 1 },
                    format!("GitHub release check failed (HTTP {}).", other.as_u16()),
                    Some(other.as_u16()),
                    None,
                    None,
                ));
            }
        }
    }

    let latest_json_url = format!("{}/latest.json", base.url);
    let resp = client.get(&latest_json_url).send().map_err(|e| {
        failure_with_meta(
            "network_error",
            5,
            format!("Failed to fetch {latest_json_url}: {e}"),
            None,
            None,
            None,
        )
    })?;
    if resp.status().is_success() {
        let text = read_capped_text(resp, MAX_CHECKSUMS_BYTES)?;
        return parse_version_from_json(&text);
    }
    if resp.status() != StatusCode::NOT_FOUND {
        return Err(failure_with_meta(
            "release_unavailable",
            if resp.status().is_server_error() {
                5
            } else {
                1
            },
            format!(
                "Release check failed at {latest_json_url} (HTTP {}).",
                resp.status().as_u16()
            ),
            Some(resp.status().as_u16()),
            None,
            None,
        ));
    }

    let latest_fallback_url = format!("{}/latest", base.url);
    let fallback = no_redirect.get(&latest_fallback_url).send().map_err(|e| {
        failure_with_meta(
            "network_error",
            5,
            format!("Failed to fetch {latest_fallback_url}: {e}"),
            None,
            None,
            None,
        )
    })?;
    if fallback.status().is_redirection()
        && let Some(loc) = fallback
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
    {
        return parse_version_from_location(loc);
    }
    if fallback.status().is_success() {
        let text = read_capped_text(fallback, MAX_CHECKSUMS_BYTES)?;
        return parse_version_from_json(&text);
    }
    Err(release_unavailable_err(
        &base.url,
        Some(fallback.status().as_u16()),
        "Could not locate latest.json or /latest redirect.",
    ))
}

fn read_capped_bytes<R: Read>(mut reader: R, limit: u64, label: &str) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut limited = (&mut reader).take(limit.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed reading {label}."))?;
    if buf.len() as u64 > limit {
        return Err(failure(
            "invalid_response",
            1,
            &format!("{label} exceeded maximum allowed size of {limit} bytes."),
        ));
    }
    Ok(buf)
}

fn read_capped_text(resp: reqwest::blocking::Response, limit: u64) -> Result<String> {
    let bytes = read_capped_bytes(resp, limit, "release metadata")?;
    String::from_utf8(bytes).context("Release metadata was not valid UTF-8.")
}

pub(crate) fn parse_sha256sums(content: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            bail!("Malformed SHA256SUMS line: {trimmed}");
        };
        let filename = rest.trim_start().trim_start_matches('*');
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) || filename.is_empty() {
            bail!("Malformed SHA256SUMS entry: {trimmed}");
        }
        map.insert(filename.to_string(), hash.to_ascii_lowercase());
    }
    Ok(map)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn select_asset_and_checksum(
    sums: &BTreeMap<String, String>,
    version: &SemVer,
    target: &str,
) -> Result<(String, String)> {
    for candidate in candidate_asset_names(version, target) {
        if let Some(expected) = sums.get(&candidate) {
            return Ok((candidate, expected.clone()));
        }
    }
    Err(failure(
        "unsupported_platform",
        1,
        &format!(
            "Release {} does not include a precompiled binary for target '{target}' in SHA256SUMS.",
            version.tag()
        ),
    ))
}

fn download_verified_archive(
    client: &Client,
    base: &ReleaseBase,
    version: &SemVer,
    target: &str,
) -> Result<(String, String, Vec<u8>)> {
    let sums_url = base.download_url(version, "SHA256SUMS");
    let sums_resp = client.get(&sums_url).send().map_err(|e| {
        failure_with_meta(
            "network_error",
            5,
            format!("Failed to download {sums_url}: {e}"),
            None,
            None,
            None,
        )
    })?;
    if !sums_resp.status().is_success() {
        let code = sums_resp.status().as_u16();
        return Err(release_unavailable_err(
            &sums_url,
            Some(code),
            "Could not download SHA256SUMS for the requested release.",
        ));
    }
    let sums_text = read_capped_text(sums_resp, MAX_CHECKSUMS_BYTES)?;
    let sums = parse_sha256sums(&sums_text)
        .map_err(|e| failure("invalid_response", 1, &format!("Invalid SHA256SUMS: {e}")))?;
    let (asset, expected_sha256) = select_asset_and_checksum(&sums, version, target)?;

    let asset_url = base.download_url(version, &asset);
    let asset_resp = client.get(&asset_url).send().map_err(|e| {
        failure_with_meta(
            "network_error",
            5,
            format!("Failed to download {asset_url}: {e}"),
            None,
            None,
            None,
        )
    })?;
    if !asset_resp.status().is_success() {
        let code = asset_resp.status().as_u16();
        return Err(release_unavailable_err(
            &asset_url,
            Some(code),
            &format!("Could not download release archive '{asset}'."),
        ));
    }
    let bytes = read_capped_bytes(asset_resp, MAX_ARCHIVE_BYTES, &asset)?;
    let actual_sha256 = sha256_hex(&bytes);
    if actual_sha256 != expected_sha256 {
        return Err(failure(
            "checksum_mismatch",
            1,
            &format!(
                "SHA-256 verification failed for {asset}: expected {expected_sha256}, got {actual_sha256}. Aborted without modifying your installation."
            ),
        ));
    }
    Ok((asset, actual_sha256, bytes))
}

pub(crate) fn extract_binary_from_tar_gz(
    archive_bytes: &[u8],
    binary_name: &str,
) -> Result<Vec<u8>> {
    let gz = GzDecoder::new(archive_bytes);
    let mut tar = tar::Archive::new(gz);
    for entry in tar.entries().context("Invalid .tar.gz release archive.")? {
        let entry = entry.context("Corrupt entry in .tar.gz release archive.")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("Invalid path in .tar.gz archive.")?;
        if path.file_name().and_then(|n| n.to_str()) == Some(binary_name) {
            return read_capped_bytes(entry, MAX_BINARY_BYTES, binary_name);
        }
    }
    Err(failure(
        "invalid_response",
        1,
        &format!("Release archive did not contain '{binary_name}'."),
    ))
}

fn read_u16_le(buf: &[u8], offset: usize) -> Result<u16> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow!("Unexpected EOF reading ZIP u16."))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow!("Unexpected EOF reading ZIP u32."))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub(crate) fn extract_binary_from_zip(archive_bytes: &[u8], binary_name: &str) -> Result<Vec<u8>> {
    const EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    const CD_SIG: u32 = 0x0201_4b50;
    const LFH_SIG: u32 = 0x0403_4b50;

    if archive_bytes.len() < 22 {
        bail!("ZIP archive is too small.");
    }
    let min_eocd = archive_bytes.len().saturating_sub(22 + 65_535);
    let eocd_pos = (min_eocd..=archive_bytes.len() - 22)
        .rev()
        .find(|&i| archive_bytes[i..i + 4] == EOCD_SIG)
        .ok_or_else(|| anyhow!("ZIP End of Central Directory signature not found."))?;

    let entries_total = usize::from(read_u16_le(archive_bytes, eocd_pos + 10)?);
    let cd_size = usize::try_from(read_u32_le(archive_bytes, eocd_pos + 12)?)
        .context("Invalid ZIP central directory size.")?;
    let cd_offset = usize::try_from(read_u32_le(archive_bytes, eocd_pos + 16)?)
        .context("Invalid ZIP central directory offset.")?;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= archive_bytes.len())
        .ok_or_else(|| anyhow!("ZIP central directory extends past end of file."))?;

    let mut pos = cd_offset;
    for _ in 0..entries_total {
        if pos + 46 > cd_end || read_u32_le(archive_bytes, pos)? != CD_SIG {
            bail!("Invalid ZIP central directory entry.");
        }
        let method = read_u16_le(archive_bytes, pos + 10)?;
        let expected_crc = read_u32_le(archive_bytes, pos + 16)?;
        let comp_size = usize::try_from(read_u32_le(archive_bytes, pos + 20)?)
            .context("Invalid ZIP compressed size.")?;
        let uncomp_size = u64::from(read_u32_le(archive_bytes, pos + 24)?);
        let name_len = usize::from(read_u16_le(archive_bytes, pos + 28)?);
        let extra_len = usize::from(read_u16_le(archive_bytes, pos + 30)?);
        let comment_len = usize::from(read_u16_le(archive_bytes, pos + 32)?);
        let lfh_offset = usize::try_from(read_u32_le(archive_bytes, pos + 42)?)
            .context("Invalid ZIP local header offset.")?;

        let name_end = pos + 46 + name_len;
        if name_end > cd_end {
            bail!("ZIP entry name extends past central directory.");
        }
        let entry_name = std::str::from_utf8(&archive_bytes[pos + 46..name_end])
            .context("ZIP entry filename is not valid UTF-8.")?;
        pos = name_end + extra_len + comment_len;

        let leaf = entry_name.rsplit(['/', '\\']).next().unwrap_or("");
        if leaf != binary_name || entry_name.ends_with('/') {
            continue;
        }
        if uncomp_size > MAX_BINARY_BYTES {
            return Err(failure(
                "invalid_response",
                1,
                &format!("ZIP entry '{entry_name}' exceeded maximum allowed size."),
            ));
        }

        if lfh_offset + 30 > archive_bytes.len()
            || read_u32_le(archive_bytes, lfh_offset)? != LFH_SIG
        {
            bail!("Invalid ZIP local file header.");
        }
        let lfh_name_len = usize::from(read_u16_le(archive_bytes, lfh_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16_le(archive_bytes, lfh_offset + 28)?);
        let data_start = lfh_offset + 30 + lfh_name_len + lfh_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .filter(|&end| end <= archive_bytes.len())
            .ok_or_else(|| anyhow!("ZIP compressed payload extends past end of archive."))?;
        let payload = &archive_bytes[data_start..data_end];

        let decoded = match method {
            0 => payload.to_vec(),
            8 => read_capped_bytes(DeflateDecoder::new(payload), MAX_BINARY_BYTES, binary_name)?,
            other => bail!("Unsupported ZIP compression method {other}."),
        };
        if decoded.len() as u64 != uncomp_size {
            bail!(
                "ZIP entry '{entry_name}' length mismatch: expected {uncomp_size}, got {}.",
                decoded.len()
            );
        }
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&decoded);
        let actual_crc = hasher.finalize();
        if actual_crc != expected_crc {
            bail!(
                "ZIP entry '{entry_name}' CRC-32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}."
            );
        }
        return Ok(decoded);
    }

    Err(failure(
        "invalid_response",
        1,
        &format!("Release archive did not contain '{binary_name}'."),
    ))
}

fn extract_binary(asset: &str, archive_bytes: &[u8], binary_name: &str) -> Result<Vec<u8>> {
    if asset.ends_with(".zip") {
        extract_binary_from_zip(archive_bytes, binary_name)
    } else if asset.ends_with(".tar.gz") || asset.ends_with(".tgz") {
        extract_binary_from_tar_gz(archive_bytes, binary_name)
    } else {
        Err(failure(
            "invalid_response",
            1,
            &format!("Unsupported release archive format for '{asset}'."),
        ))
    }
}

#[derive(Debug, Clone)]
struct InstallPaths {
    program: PathBuf,
    alias: PathBuf,
}

fn resolve_install_paths(current_exe: &Path) -> Result<InstallPaths> {
    let exe_name = if cfg!(windows) {
        "fishaudio.exe"
    } else {
        "fishaudio"
    };
    let alias_name = if cfg!(windows) { "fa.exe" } else { "fa" };

    let resolved = match fs::canonicalize(current_exe) {
        Ok(path) => path,
        Err(_) => current_exe.to_path_buf(),
    };
    let parent = resolved.parent().ok_or_else(|| {
        anyhow!(
            "Cannot determine installation directory for {}",
            resolved.display()
        )
    })?;

    let file_name = resolved.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let sibling_program = parent.join(exe_name);
    let program = if file_name.eq_ignore_ascii_case(alias_name) && sibling_program.is_file() {
        sibling_program
    } else {
        resolved
    };
    let program_dir = program.parent().ok_or_else(|| {
        anyhow!(
            "Cannot determine parent directory for {}",
            program.display()
        )
    })?;
    Ok(InstallPaths {
        alias: program_dir.join(alias_name),
        program,
    })
}

fn verify_staged_binary(staged_path: &Path) -> Result<String> {
    let output = Command::new(staged_path)
        .arg("--version")
        .output()
        .with_context(|| {
            format!(
                "Failed to execute downloaded binary {} for verification.",
                staged_path.display()
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(failure(
            "invalid_response",
            1,
            &format!(
                "Downloaded binary failed --version check (exit {:?}): {}",
                output.status.code(),
                stderr.trim()
            ),
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.to_ascii_lowercase().contains("fishaudio") {
        return Err(failure(
            "invalid_response",
            1,
            &format!("Downloaded binary returned unexpected --version output: '{stdout}'."),
        ));
    }
    Ok(stdout)
}

#[cfg(unix)]
fn is_managed_unix_alias(alias: &Path, program: &Path) -> bool {
    let Some(program_name) = program.file_name() else {
        return false;
    };
    match fs::read_link(alias) {
        Ok(target) => target == Path::new(program_name) || target == program,
        Err(_) => false,
    }
}

#[cfg(any(windows, test))]
fn files_have_same_content(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if !ma.is_file() || !mb.is_file() || ma.len() != mb.len() {
        return false;
    }
    let (Ok(ba), Ok(bb)) = (fs::read(a), fs::read(b)) else {
        return false;
    };
    ba == bb
}

#[cfg(any(windows, test))]
fn replace_temp_path_with_backup(
    staged: tempfile::TempPath,
    program: &Path,
    alias: &Path,
) -> Result<()> {
    let backup = PathBuf::from(format!("{}.old", program.display()));
    let alias_backup = PathBuf::from(format!("{}.old", alias.display()));
    let _ = fs::remove_file(&backup);
    let _ = fs::remove_file(&alias_backup);

    let alias_was_managed = alias.exists() && files_have_same_content(alias, program);

    if program.exists() {
        fs::rename(program, &backup).with_context(|| {
            format!(
                "Cannot move existing binary {} aside before updating.",
                program.display()
            )
        })?;
    }

    if let Err(err) = staged.persist(program) {
        if backup.exists() {
            let _ = fs::rename(&backup, program);
        }
        return Err(anyhow!(
            "Failed to install updated binary to {}: {}",
            program.display(),
            err.error
        ));
    }

    if alias_was_managed && alias != program {
        let _ = fs::rename(alias, &alias_backup);
        if fs::hard_link(program, alias).is_err() {
            fs::copy(program, alias).with_context(|| {
                format!(
                    "Failed to refresh short command alias at {}.",
                    alias.display()
                )
            })?;
        }
    }

    let _ = fs::remove_file(&backup);
    let _ = fs::remove_file(&alias_backup);
    Ok(())
}

fn install_staged_binary(binary_bytes: &[u8], paths: &InstallPaths) -> Result<String> {
    let dir = paths.program.parent().ok_or_else(|| {
        anyhow!(
            "Cannot determine installation directory for {}",
            paths.program.display()
        )
    })?;
    let mut staged = NamedTempFile::new_in(dir).with_context(|| {
        format!(
            "Cannot write to installation directory {}. Check directory permissions.",
            dir.display()
        )
    })?;
    staged
        .write_all(binary_bytes)
        .context("Failed writing staged binary.")?;
    staged
        .as_file()
        .sync_all()
        .context("Failed flushing staged binary.")?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mask = super::PROCESS_UMASK.get().copied().unwrap_or(0o022);
        let mode = (0o777 & !mask) | 0o700;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(mode))
            .context("Failed setting executable permissions on staged binary.")?;
    }

    // Close write handle before executing on Windows/Linux (avoids ETXTBSY).
    let staged_temp = staged.into_temp_path();
    let version_line = verify_staged_binary(&staged_temp)?;

    #[cfg(unix)]
    {
        let alias_managed = is_managed_unix_alias(&paths.alias, &paths.program);
        staged_temp.persist(&paths.program).map_err(|e| {
            anyhow!(
                "Failed to replace {} with updated binary: {}",
                paths.program.display(),
                e.error
            )
        })?;
        if alias_managed
            && paths.alias != paths.program
            && let Some(program_name) = paths.program.file_name()
        {
            let tmp_link = dir.join(format!(".fa.link.{}", std::process::id()));
            let _ = fs::remove_file(&tmp_link);
            if std::os::unix::fs::symlink(program_name, &tmp_link).is_ok() {
                let _ = fs::rename(&tmp_link, &paths.alias);
            }
        }
    }

    #[cfg(windows)]
    {
        replace_temp_path_with_backup(staged_temp, &paths.program, &paths.alias)?;
    }

    Ok(version_line)
}

fn package_upgrade(program: &Path) -> Option<&'static str> {
    let prefix = program.parent()?.parent()?;
    if prefix.join("share/fishaudio/homebrew").is_file() {
        Some("brew upgrade fishaudio/tap/fishaudio")
    } else if prefix.join("share/fishaudio/apt").is_file() {
        Some("sudo apt update && sudo apt install --only-upgrade fishaudio")
    } else {
        None
    }
}

pub(crate) fn execute(args: Args, _json_mode: bool) -> Result<Output> {
    let _ = args.yes;
    let base = ReleaseBase::resolve(args.base_url.as_deref())?;
    let current = SemVer::parse(CURRENT_VERSION)?;
    let current_exe =
        std::env::current_exe().context("Cannot determine the current executable path.")?;
    let paths = resolve_install_paths(&current_exe)?;
    let upgrade = package_upgrade(&paths.program);
    if !args.check
        && let Some(command) = upgrade
    {
        return Err(failure(
            "managed_installation",
            2,
            &format!("This installation is managed by a package manager. Run `{command}`."),
        ));
    }

    let target_version = match args.version.as_deref() {
        Some(raw) => SemVer::parse(raw).map_err(|e| failure("invalid_input", 2, &e.to_string()))?,
        None => fetch_latest_version(&base, Duration::from_secs(30))?,
    };

    let primary_asset = candidate_asset_names(&target_version, BUILD_TARGET)
        .into_iter()
        .next()
        .unwrap_or_default();

    if args.check {
        let update_available = target_version > current;
        let _ = write_cached_check(&target_version);
        let data = json!({
            "current_version": current.to_string(),
            "latest_version": target_version.to_string(),
            "update_available": update_available,
            "target": BUILD_TARGET,
            "asset": primary_asset,
            "install_path": paths.program.display().to_string(),
            "release_base_url": base.url,
        });
        let human = if update_available {
            let command = upgrade.unwrap_or("fa update");
            format!(
                "Update available: {current} -> {target_version} ({BUILD_TARGET}). Run `{command}` to install."
            )
        } else {
            format!("fishaudio {current} is up to date.")
        };
        return Ok(Output::new(data, human));
    }

    if target_version < current && !args.force {
        return Err(failure(
            "invalid_input",
            2,
            &format!(
                "Target version {target_version} is older than installed {current}. Pass --force to downgrade."
            ),
        ));
    }

    if target_version == current && !args.force {
        let data = json!({
            "status": "up_to_date",
            "current_version": current.to_string(),
            "target_version": target_version.to_string(),
            "updated": false,
            "target": BUILD_TARGET,
            "install_path": paths.program.display().to_string(),
        });
        return Ok(Output::new(
            data,
            format!("fishaudio {current} is already up to date."),
        ));
    }

    let client = http_client(Duration::from_secs(120), Policy::limited(5))?;
    let (asset, sha256, archive_bytes) =
        download_verified_archive(&client, &base, &target_version, BUILD_TARGET)?;
    let binary_name = expected_binary_name(BUILD_TARGET);
    let binary_bytes = extract_binary(&asset, &archive_bytes, binary_name)?;
    let verified_version_output = install_staged_binary(&binary_bytes, &paths)?;
    let _ = write_cached_check(&target_version);

    let data = json!({
        "status": "updated",
        "previous_version": current.to_string(),
        "version": target_version.to_string(),
        "updated": true,
        "target": BUILD_TARGET,
        "asset": asset,
        "sha256": sha256,
        "install_path": paths.program.display().to_string(),
        "verified_version": verified_version_output,
    });
    let human = format!(
        "Updated fishaudio from {current} to {target_version} ({}).",
        paths.program.display()
    );
    Ok(Output::new(data, human))
}

#[derive(Serialize, Deserialize)]
struct CachedUpdateCheck {
    checked_at: u64,
    latest_version: String,
}

fn cache_file_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("FISHAUDIO_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("update-check.json"));
    }
    dirs::home_dir().map(|h| h.join(".fishaudio").join("update-check.json"))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_cached_check(latest: &SemVer) -> Result<()> {
    let Some(path) = cache_file_path() else {
        return Ok(());
    };
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if !parent.is_dir() {
        return Ok(());
    }
    let payload = serde_json::to_vec(&CachedUpdateCheck {
        checked_at: now_unix_secs(),
        latest_version: latest.to_string(),
    })?;
    let mut staged = NamedTempFile::new_in(parent)?;
    staged.write_all(&payload)?;
    let _ = staged.persist(path);
    Ok(())
}

pub(crate) fn maybe_print_update_notice(json_errors: bool) {
    if json_errors || !io::stderr().is_terminal() {
        return;
    }
    if !std::env::var_os("FISHAUDIO_UPDATE_CHECK").is_some_and(|v| v == "1") {
        return;
    }
    let Ok(current) = SemVer::parse(CURRENT_VERSION) else {
        return;
    };
    let now = now_unix_secs();
    let cached_latest = cache_file_path()
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<CachedUpdateCheck>(&b).ok())
        .filter(|entry| now.saturating_sub(entry.checked_at) < PASSIVE_CACHE_TTL_SECS)
        .and_then(|entry| SemVer::parse(&entry.latest_version).ok());

    let latest = match cached_latest {
        Some(v) => v,
        None => {
            let Ok(base) = ReleaseBase::resolve(None) else {
                return;
            };
            let Ok(v) = fetch_latest_version(&base, Duration::from_millis(1500)) else {
                return;
            };
            let _ = write_cached_check(&v);
            v
        }
    };

    if latest > current {
        let command = std::env::current_exe()
            .ok()
            .and_then(|path| package_upgrade(&path))
            .unwrap_or("fa update");
        eprintln!(
            "Notice: fishaudio {latest} is available (installed: {current}). Run `{command}` to upgrade."
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder, write::GzEncoder};

    fn build_test_zip(filename: &str, payload: &[u8], deflate: bool) -> Vec<u8> {
        let mut crc_hasher = crc32fast::Hasher::new();
        crc_hasher.update(payload);
        let crc = crc_hasher.finalize();

        let (method, compressed): (u16, Vec<u8>) = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(payload).unwrap();
            (8, enc.finish().unwrap())
        } else {
            (0, payload.to_vec())
        };

        let name_bytes = filename.as_bytes();
        let mut out = Vec::new();
        // Local File Header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&compressed);

        let cd_offset = out.len() as u32;
        // Central Directory Header
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(&0u16.to_le_bytes()); // comment
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        out.extend_from_slice(&0u32.to_le_bytes()); // external attr
        out.extend_from_slice(&0u32.to_le_bytes()); // lfh offset
        out.extend_from_slice(name_bytes);

        let cd_size = (out.len() as u32) - cd_offset;
        // End of Central Directory
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // start disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries total
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    #[test]
    fn semver_parsing_and_ordering() {
        let a = SemVer::parse("v0.0.1").unwrap();
        let b = SemVer::parse("0.1.0-rc.1").unwrap();
        let c = SemVer::parse("0.1.0").unwrap();
        let d = SemVer::parse("0.1.1").unwrap();
        assert!(a < b);
        assert!(b < c);
        assert!(c < d);
        assert_eq!(c.tag(), "v0.1.0");

        for bad in ["", "0.1", "v0.1.0/../../etc", "0.1..0", "1.2.x", "0.1.0-"] {
            assert!(SemVer::parse(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn parse_sha256sums_supports_standard_and_binary_marker() {
        let digest = "a".repeat(64);
        let text = format!(
            "# comment\n{digest}  fishaudio-v0.1.0-aarch64-apple-darwin.tar.gz\n{digest} *fishaudio-v0.1.0-x86_64-pc-windows-msvc.zip\n"
        );
        let map = parse_sha256sums(&text).unwrap();
        assert_eq!(
            map.get("fishaudio-v0.1.0-aarch64-apple-darwin.tar.gz")
                .map(String::as_str),
            Some(digest.as_str())
        );
        assert_eq!(
            map.get("fishaudio-v0.1.0-x86_64-pc-windows-msvc.zip")
                .map(String::as_str),
            Some(digest.as_str())
        );
    }

    #[test]
    fn tar_gz_extraction_finds_binary() {
        let payload = b"fake-elf-binary-bytes";
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, "fishaudio", &payload[..])
                .unwrap();
            builder.finish().unwrap();
        }
        let archive = gz.finish().unwrap();
        let extracted = extract_binary_from_tar_gz(&archive, "fishaudio").unwrap();
        assert_eq!(extracted, payload);
    }

    #[test]
    fn zip_extraction_supports_stored_deflate_and_detects_crc_mismatch() {
        let payload = b"MZ\x90\x00fake-windows-pe-payload-for-fishaudio-cli";
        let stored_zip = build_test_zip("fishaudio.exe", payload, false);
        assert_eq!(
            extract_binary_from_zip(&stored_zip, "fishaudio.exe").unwrap(),
            payload
        );

        let deflated_zip = build_test_zip("nested/fishaudio.exe", payload, true);
        assert_eq!(
            extract_binary_from_zip(&deflated_zip, "fishaudio.exe").unwrap(),
            payload
        );

        let mut corrupted = stored_zip.clone();
        // Flip one byte inside the stored payload right after LFH (30 + 13 = 43)
        corrupted[45] ^= 0xff;
        assert!(extract_binary_from_zip(&corrupted, "fishaudio.exe").is_err());
    }

    #[test]
    fn replace_with_backup_updates_binary_and_refreshes_managed_alias() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("fishaudio.exe");
        let alias = dir.path().join("fa.exe");
        fs::write(&program, b"old-binary-v1").unwrap();
        fs::hard_link(&program, &alias).unwrap();

        let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"new-binary-v2").unwrap();

        replace_temp_path_with_backup(staged.into_temp_path(), &program, &alias).unwrap();
        assert_eq!(fs::read(&program).unwrap(), b"new-binary-v2");
        assert_eq!(fs::read(&alias).unwrap(), b"new-binary-v2");
    }

    #[test]
    fn replace_with_backup_preserves_foreign_alias() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("fishaudio.exe");
        let alias = dir.path().join("fa.exe");
        fs::write(&program, b"old-binary-v1").unwrap();
        fs::write(&alias, b"some-other-tool").unwrap();

        let mut staged = NamedTempFile::new_in(dir.path()).unwrap();
        staged.write_all(b"new-binary-v2").unwrap();

        replace_temp_path_with_backup(staged.into_temp_path(), &program, &alias).unwrap();
        assert_eq!(fs::read(&program).unwrap(), b"new-binary-v2");
        assert_eq!(fs::read(&alias).unwrap(), b"some-other-tool");
    }

    #[test]
    fn windows_target_falls_back_between_msvc_and_gnu() {
        let ver = SemVer::parse("0.1.0").unwrap();
        let mut sums = BTreeMap::new();
        let digest = "b".repeat(64);
        sums.insert(
            "fishaudio-v0.1.0-x86_64-pc-windows-gnu.zip".to_string(),
            digest.clone(),
        );
        let (asset, hash) =
            select_asset_and_checksum(&sums, &ver, "x86_64-pc-windows-msvc").unwrap();
        assert_eq!(asset, "fishaudio-v0.1.0-x86_64-pc-windows-gnu.zip");
        assert_eq!(hash, digest);
    }

    #[test]
    fn release_url_enforces_https_for_remote_hosts() {
        assert!(validate_release_url(&Url::parse("https://example.com/releases").unwrap()).is_ok());
        assert!(validate_release_url(&Url::parse("http://127.0.0.1:8080").unwrap()).is_ok());
        assert!(validate_release_url(&Url::parse("http://localhost:8080").unwrap()).is_ok());
        assert!(validate_release_url(&Url::parse("http://example.com/releases").unwrap()).is_err());
    }
}
