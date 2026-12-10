//! Policy-bounded, per-account cross-process OAuth refresh exclusion.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;

pub(super) struct Policy {
    pub directory: PathBuf,
    pub timeout: Duration,
    pub poll: Duration,
}

impl Policy {
    pub fn load() -> Result<Self> {
        let raw =
            crate::routing_policy::load_raw().context("OAuth refresh requires routing policy")?;
        Self::parse(&raw)
    }

    pub fn parse(raw: &serde_json::Value) -> Result<Self> {
        let block = raw
            .pointer("/invariants/oauth_refresh_lock")
            .context("invariants.oauth_refresh_lock missing")?;
        let milliseconds = |key: &str| -> Result<Duration> {
            let value = block[key]
                .as_u64()
                .filter(|v| *v > 0)
                .with_context(|| format!("invariants.oauth_refresh_lock.{key} must be positive"))?;
            Ok(Duration::from_millis(value))
        };
        let directory = block["lock_dir"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("invariants.oauth_refresh_lock.lock_dir missing")?;
        let directory = if let Some(relative) = directory.strip_prefix("~/") {
            crate::storage::user_home_path(relative)?
        } else {
            PathBuf::from(directory)
        };
        ensure!(
            directory.is_absolute(),
            "OAuth refresh lock_dir must be absolute"
        );
        let timeout = milliseconds("timeout_ms")?;
        let poll = milliseconds("poll_interval_ms")?;
        ensure!(
            poll <= timeout,
            "OAuth refresh poll_interval_ms exceeds timeout_ms"
        );
        Ok(Self {
            directory,
            timeout,
            poll,
        })
    }
}

#[cfg(unix)]
pub(super) async fn acquire(
    policy: &Policy,
    key: &str,
    deadline: tokio::time::Instant,
) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    std::fs::create_dir_all(&policy.directory)?;
    let metadata = std::fs::symlink_metadata(&policy.directory)?;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "Unsafe OAuth refresh lock directory"
    );
    // Like account_store sidecars, retain the inode permanently, even after release.
    let path = policy
        .directory
        .join(format!("{:x}.lock", Sha256::digest(key.as_bytes())));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.nlink() == 1
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o600,
        "Unsafe OAuth refresh lock file"
    );
    loop {
        ensure!(
            tokio::time::Instant::now() < deadline,
            "OAuth refresh lock timeout"
        );
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        if !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            return Err(error.into());
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + policy.poll)).await;
    }
}

#[cfg(not(unix))]
pub(super) async fn acquire(_: &Policy, _: &str, _: tokio::time::Instant) -> Result<std::fs::File> {
    anyhow::bail!("Cross-process OAuth refresh locking unavailable on this platform")
}
