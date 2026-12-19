use super::{Credentials, invalid_credentials};
use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
const FILENAME: &str = "auth.json";
#[cfg(windows)]
const FILENAME: &str = "auth.bin";

pub(super) struct Session {
    path: PathBuf,
    _lock: File,
}

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    let created = DirBuilder::new().mode(0o700).create(dir);
    #[cfg(windows)]
    let created = DirBuilder::new().create(dir);
    match created {
        Ok(()) => (),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e).with_context(|| format!("Cannot create {}", dir.display())),
    }
    let meta = fs::symlink_metadata(dir)?;
    ensure!(meta.is_dir(), "{} must be a directory.", dir.display());
    #[cfg(unix)]
    {
        // geteuid takes no arguments and has no failure mode.
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "{} must be owned by your account with permissions 0700.",
            dir.display()
        );
    }
    Ok(())
}

impl Session {
    pub(super) fn open(dir: &Path) -> Result<Self> {
        ensure_private_dir(dir)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let lock = options.open(dir.join("session.lock"))?;
        ensure!(lock.metadata()?.is_file(), "Invalid session lock.");
        fs2::FileExt::lock_exclusive(&lock)?;
        Ok(Self {
            path: dir.join(FILENAME),
            _lock: lock,
        })
    }

    pub(super) fn installation_id(&self) -> Result<String> {
        let dir = self.path.parent().expect("session path includes directory");
        let path = dir.join("device-id");
        match fs::read_to_string(&path) {
            Ok(id) => {
                ensure!(
                    id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()),
                    "Invalid installation ID."
                );
                Ok(id)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                use rand::RngCore;
                let mut bytes = [0u8; 16];
                rand::rngs::OsRng.fill_bytes(&mut bytes);
                let id = format!("{:032x}", u128::from_be_bytes(bytes));
                let mut temp = tempfile::NamedTempFile::new_in(dir)?;
                temp.write_all(id.as_bytes())?;
                temp.as_file().sync_all()?;
                temp.persist_noclobber(path)?;
                Ok(id)
            }
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn read(&self) -> Result<Option<Credentials>> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let mut file = match options.open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("Cannot read the local session file"),
        };
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "Invalid local session file.");
        #[cfg(unix)]
        ensure!(
            meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "The session file must be owned by your account with permissions 0600."
        );
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        #[cfg(windows)]
        let bytes = dpapi(&bytes, false)?;
        Ok(Some(
            serde_json::from_slice(&bytes).map_err(|_| invalid_credentials())?,
        ))
    }

    pub(super) fn save(&self, creds: &Credentials) -> Result<()> {
        let dir = self.path.parent().expect("session path includes directory");
        let bytes = serde_json::to_vec(creds)?;
        #[cfg(windows)]
        let bytes = dpapi(&bytes, true)?;
        // tempfile creates mode 0600 on Unix, before any tokens are written.
        let mut staged = tempfile::NamedTempFile::new_in(dir)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        staged
            .persist(&self.path)
            .context("Cannot save the local session")?;
        #[cfg(unix)]
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub(super) fn record_pending_revocation(&self, device: &super::Device) -> Result<()> {
        let dir = self.path.parent().expect("session path includes directory");
        let path = dir.join("pending-revocations.json");
        let mut pending: Vec<serde_json::Value> = match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let row = serde_json::json!({"team_id":device.team_id, "key_id":device.key_id});
        if !pending.contains(&row) {
            pending.push(row);
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, &pending)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    pub(super) fn remove(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context("Cannot remove the local session"),
        }
    }
}

#[cfg(windows)]
fn dpapi(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // Both APIs only read input. On success Windows owns the output buffer until LocalFree.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        ensure!(
            ok != 0,
            "Cannot access the session using this Windows account. Sign in again."
        );
        let result = if output.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}
