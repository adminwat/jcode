use super::*;
use jcode_harness_api::write_frame;

impl JcodeClient {
    /// Opt-in registry admission before all dispatch, including the handshake.
    /// Existing connect/connect_with/SSH clients remain unmanaged.
    pub fn connect_with_managed(
        transport: Box<dyn Transport>,
        options: ConnectOptions,
        boundary: jcode_harness_api::ManagedBoundary,
    ) -> Result<Self> {
        boundary
            .admit(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
                "typed_sdk",
            )
            .map_err(jcode_harness_api::FrameError::Io)?;
        let path = options.socket_path.clone().unwrap_or_else(api_socket_path);
        Self::over(transport, &options, path, false, None, Some(boundary))
    }

    pub(super) fn write(&self, frame: ClientFrame) -> Result<()> {
        if self.inner.closed.load(Ordering::Relaxed) {
            return Err(self.disconnect_error());
        }
        if let Some(boundary) = &self.inner.managed_boundary {
            boundary
                .admit(
                    env!("CARGO_PKG_NAME"),
                    env!("CARGO_PKG_VERSION"),
                    "typed_sdk",
                )
                .map_err(jcode_harness_api::FrameError::Io)?;
        }
        let mut writer = self.inner.writer.lock().map_err(poisoned)?;
        write_frame(&mut *writer, &frame).map_err(|error| {
            if let Some(process) = &self.inner.ssh_process {
                process.shutdown();
                Error::new(
                    ErrorKind::Disconnected,
                    format!("{error}; {}", process.diagnostic()),
                )
            } else {
                Error::from(error)
            }
        })
    }
}
