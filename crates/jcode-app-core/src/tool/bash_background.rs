use super::*;

/// Watchdog limits for one background command. Each comes from the call
/// (`timeout`) or `[tools]` in config.toml; `None` means that limit is off.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct BackgroundLimits {
    pub(super) runtime: Option<Duration>,
    pub(super) idle: Option<Duration>,
    pub(super) max_line_bytes: Option<usize>,
}

impl BackgroundLimits {
    /// The stricter of the per-call timeout and the configured runtime limit.
    pub(super) fn resolve(call_timeout: Option<Duration>) -> Self {
        let tools = &crate::config::config().tools;
        let configured = tools.background_max_runtime_ms.map(Duration::from_millis);
        Self {
            runtime: match (call_timeout, configured) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
            idle: tools.background_idle_timeout_ms.map(Duration::from_millis),
            max_line_bytes: tools.background_max_line_bytes,
        }
    }
}

/// Why a background command stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BackgroundEnd {
    Exited,
    RuntimeLimit,
    IdleLimit,
}

/// Append `bytes` to the line being built, keeping at most `cap` bytes total.
fn push_capped(kept: &mut Vec<u8>, cap: Option<usize>, bytes: &[u8]) {
    let room = cap.map_or(bytes.len(), |cap| {
        cap.saturating_sub(kept.len()).min(bytes.len())
    });
    kept.extend_from_slice(&bytes[..room]);
}

/// Line reader that keeps at most `cap` bytes of any one line and drops the
/// rest, so a newline-free stream cannot grow a task buffer without bound.
///
/// Cancel-safe for `select!`: the partial line lives in the struct and the
/// only await is `fill_buf`, which leaves unread bytes in the `BufReader`, so a
/// line interrupted by another branch resumes where it stopped.
struct CappedLines<R> {
    reader: BufReader<R>,
    kept: Vec<u8>,
    cap: Option<usize>,
}

impl<R: tokio::io::AsyncRead + Unpin> CappedLines<R> {
    fn new(reader: R, cap: Option<usize>) -> Self {
        Self {
            reader: BufReader::new(reader),
            kept: Vec::new(),
            cap,
        }
    }

    fn take_line(&mut self) -> String {
        let mut line = std::mem::take(&mut self.kept);
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        String::from_utf8_lossy(&line).into_owned()
    }

    /// Next line, `None` at EOF.
    async fn next_line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let chunk = self.reader.fill_buf().await?;
            if chunk.is_empty() {
                return Ok((!self.kept.is_empty()).then(|| self.take_line()));
            }
            let (take, done) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            push_capped(&mut self.kept, self.cap, &chunk[..take]);
            self.reader.consume(take);
            if done {
                return Ok(Some(self.take_line()));
            }
        }
    }

    /// Every complete line already written, without waiting for more: the
    /// `BufReader`'s buffer, then the pipe read directly and non-blocking until
    /// it is empty. Called after the process group is dead, so what is in the
    /// kernel buffer is all its members ever wrote. Reading the descriptor
    /// directly (not through the reactor) makes this independent of whether
    /// the runtime has seen the readiness event yet. A trailing partial line is
    /// returned as the last line.
    #[cfg(unix)]
    fn drain_ready(&mut self) -> Vec<String>
    where
        R: std::os::fd::AsRawFd,
    {
        let mut bytes = self.reader.buffer().to_vec();
        let n = bytes.len();
        self.reader.consume(n);
        let fd = self.reader.get_ref().as_raw_fd();
        // SAFETY: fd is owned by `self.reader` and stays open for this call.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        let mut buf = [0u8; 8192];
        loop {
            // SAFETY: buf is valid for buf.len() bytes.
            let read = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if read <= 0 {
                break; // 0 = EOF, -1 = EAGAIN (empty) or error: nothing more is ready
            }
            bytes.extend_from_slice(&buf[..read as usize]);
        }
        let mut lines = Vec::new();
        for piece in bytes.split_inclusive(|b| *b == b'\n') {
            push_capped(&mut self.kept, self.cap, piece);
            if piece.ends_with(b"\n") {
                lines.push(self.take_line());
            }
        }
        if !self.kept.is_empty() {
            lines.push(self.take_line());
        }
        lines
    }
}

/// Stream a spawned background command's output into `on_line` until the
/// command ends, then reap its whole process group.
///
/// The command must be its own process group leader (`build_shell_command`
/// does `setsid`). Ending on pipe EOF hung forever when the command exited
/// but a descendant kept the inherited stdout/stderr open, so the loop ends
/// when the primary process exits (or a runtime/idle limit fires), and the
/// whole group is killed before the readers are drained and dropped. Killing
/// the group closes the descendants' copies of the pipes; dropping the readers
/// closes ours. Output already written stays readable and is drained without
/// waiting on anything that is still alive.
pub(super) async fn stream_and_reap_background(
    mut child: tokio::process::Child,
    limits: BackgroundLimits,
    output_path: &Path,
    file: &mut tokio::fs::File,
) -> Result<(BackgroundEnd, Option<std::process::ExitStatus>)> {
    let pgid = child.id();
    let mut stdout = child
        .stdout
        .take()
        .map(|s| CappedLines::new(s, limits.max_line_bytes));
    let mut stderr = child
        .stderr
        .take()
        .map(|s| CappedLines::new(s, limits.max_line_bytes));
    let started = tokio::time::Instant::now();
    let mut last_output = started;
    let mut exit = None;
    let end = loop {
        let runtime_at = limits
            .runtime
            .map(|limit| (started + limit, BackgroundEnd::RuntimeLimit));
        let idle_at = limits
            .idle
            .map(|limit| (last_output + limit, BackgroundEnd::IdleLimit));
        let deadline = match (runtime_at, idle_at) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (a, b) => a.or(b),
        };
        tokio::select! {
            line = async {
                match stdout.as_mut() {
                    Some(r) => r.next_line().await,
                    None => std::future::pending().await,
                }
            }, if stdout.is_some() => match line {
                Ok(Some(line)) => {
                    last_output = tokio::time::Instant::now();
                    handle_background_output_line(output_path, file, &line, false).await;
                }
                _ => stdout = None,
            },
            line = async {
                match stderr.as_mut() {
                    Some(r) => r.next_line().await,
                    None => std::future::pending().await,
                }
            }, if stderr.is_some() => match line {
                Ok(Some(line)) => {
                    last_output = tokio::time::Instant::now();
                    handle_background_output_line(output_path, file, &line, true).await;
                }
                _ => stderr = None,
            },
            status = child.wait() => {
                exit = Some(status?);
                break BackgroundEnd::Exited;
            },
            _ = async {
                match deadline {
                    Some((at, _)) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            }, if deadline.is_some() => {
                break deadline.map_or(BackgroundEnd::RuntimeLimit, |(_, why)| why);
            },
        }
    };
    reap_process_group(pgid, &mut child).await;
    // The group is dead, so nothing inside it can write again: take exactly
    // what is already in the pipes, then drop the readers, closing our
    // descriptors. A writer that escaped the group never holds this open.
    #[cfg(unix)]
    {
        let out = stdout
            .as_mut()
            .map_or_else(Vec::new, CappedLines::drain_ready);
        let err = stderr
            .as_mut()
            .map_or_else(Vec::new, CappedLines::drain_ready);
        for (lines, is_stderr) in [(out, false), (err, true)] {
            for line in lines {
                handle_background_output_line(output_path, file, &line, is_stderr).await;
            }
        }
    }
    drop(stdout);
    drop(stderr);
    if exit.is_none() {
        exit = match child.try_wait() {
            Ok(status) => status,
            Err(error) => {
                crate::logging::warn(&format!("Background exit status unavailable: {error}"));
                None
            }
        };
    }
    Ok((end, exit))
}

/// Kill every process in `pgid`'s group (the leader may already be gone) and
/// collect the leader so it is never left a zombie.
async fn reap_process_group(_pgid: Option<u32>, child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = _pgid
        && let Err(error) = crate::platform::signal_detached_process_group(pid, libc::SIGKILL)
    {
        crate::logging::warn(&format!("Background group cleanup failed: {error}"));
    }
    if let Err(error) = child.start_kill() {
        crate::logging::warn(&format!("Background leader kill failed: {error}"));
    }
    if let Err(error) = child.wait().await {
        crate::logging::warn(&format!("Background leader reap failed: {error}"));
    }
}
