//! Explicit managed-boundary admission through the configured registry owner.
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Opt-in owner configuration and registry boundary identifier.
/// Unmanaged clients never discover configuration or invoke a subprocess.
#[derive(Clone, Debug)]
pub struct ManagedBoundary {
    config: PathBuf,
    id: String,
}

impl ManagedBoundary {
    pub fn new(config: impl Into<PathBuf>, id: impl Into<String>) -> Self {
        Self {
            config: config.into(),
            id: id.into(),
        }
    }

    /// Recheck approval, exact locked version and typed source at every dispatch.
    /// The owner resolves repositories. This consumer never guesses a checkout.
    pub fn admit(&self, package: &str, version: &str, kind: &str) -> io::Result<()> {
        let denied = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "managed boundary admission denied",
            )
        };
        let config = self.config.canonicalize()?;
        let root = config.parent().ok_or_else(denied)?;
        let mut child = Command::new("python3")
            .arg(root.join(Path::new("scripts/control-plane.py")))
            .arg("boundary")
            .arg(&self.id)
            .env("CONTROL_PLANE_CONFIG", &config)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if start.elapsed() >= Duration::from_millis(2500) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "managed boundary owner timed out",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(denied());
        }
        let entry: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|_| denied())?;
        if entry["approved"] != true
            || entry["approval"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty())
            || entry["package"] != package
            || entry["version"] != version
            || entry["kind"] != kind
        {
            return Err(denied());
        }
        Ok(())
    }
}
