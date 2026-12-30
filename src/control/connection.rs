use super::{
    decode_workspace_response, read_control_message, set_close_on_exec, ControlConnection,
    ControlRequest, ControlResponse, InputHeld, MissingHello, MAX_CONTROL_REQUEST_BYTES,
    MAX_CONTROL_RESPONSE_BYTES,
};
use crate::protocol::{self, ClientKind, Declaration, Hello, HelloKind};
use anyhow::{anyhow, bail, Context, Result};
use std::os::fd::AsRawFd;
use std::path::Path;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

impl ControlConnection {
    pub async fn connect(socket: &Path) -> Result<Self> {
        Self::connect_for_kind(socket, ClientKind::HumanCli).await
    }

    pub async fn connect_for_kind(socket: &Path, kind: ClientKind) -> Result<Self> {
        Self::negotiate(socket, kind, None).await
    }

    pub(crate) async fn connect_desktop(
        socket: &Path,
        instance_key: &str,
        incarnation: &str,
    ) -> Result<Self> {
        Self::negotiate(
            socket,
            ClientKind::HumanCli,
            Some((instance_key, incarnation)),
        )
        .await
    }

    async fn negotiate(
        socket: &Path,
        kind: ClientKind,
        desktop: Option<(&str, &str)>,
    ) -> Result<Self> {
        let required = if desktop.is_some() {
            protocol::DESKTOP_FEATURES
        } else {
            kind.features()
        };
        let stream = UnixStream::connect(socket)
            .await
            .with_context(|| format!("connect to {}", socket.display()))?;
        set_close_on_exec(stream.as_raw_fd())?;
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let hello = Hello {
            kind: HelloKind::Hello,
            declaration: Declaration {
                generation: protocol::GENERATION,
                client_kind: kind,
                required_features: required
                    .iter()
                    .map(|feature| (*feature).to_owned())
                    .collect(),
            },
        };
        let mut frame = serde_json::to_vec(&hello)?;
        frame.push(b'\n');
        writer.write_all(&frame).await?;
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            read_control_message(
                &mut reader,
                MAX_CONTROL_REQUEST_BYTES,
                "control protocol response",
            ),
        )
        .await
        .with_context(|| format!("Protocol negotiation timed out. {}", protocol::GUIDANCE))??;
        let response = response.context(MissingHello)?;
        let response: serde_json::Value = serde_json::from_slice(&response).map_err(|_| {
            anyhow!(
                "The service returned an invalid protocol response. {}",
                protocol::GUIDANCE
            )
        })?;
        if let Some(error) = response.get("protocol_error") {
            let reason = error
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("malformed");
            bail!(
                "Protocol negotiation refused ({reason}). {}",
                protocol::GUIDANCE
            );
        }
        let descriptor = response.get("descriptor").ok_or_else(|| {
            anyhow!(
                "The service may be older or may have closed the connection. {}",
                protocol::GUIDANCE
            )
        })?;
        let generation = descriptor
            .get("generation")
            .and_then(serde_json::Value::as_u64);
        let instance_id = descriptor
            .get("instance_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let version = descriptor
            .get("server_version")
            .and_then(serde_json::Value::as_str);
        let features = descriptor
            .get("supported_features")
            .and_then(serde_json::Value::as_array);
        if response.get("ok") != Some(&serde_json::Value::Bool(true))
            || generation != Some(protocol::GENERATION as u64)
            || instance_id.is_empty()
            || !version.is_some_and(|value| !value.is_empty())
            || !features.is_some_and(|values| {
                values.iter().all(serde_json::Value::is_string)
                    && required
                        .iter()
                        .all(|required| values.iter().any(|value| value.as_str() == Some(required)))
            })
        {
            bail!(
                "The service returned an incompatible protocol descriptor. {}",
                protocol::GUIDANCE
            );
        }
        if let Some((key, boot)) = desktop {
            if response["instance_key"] != key || response["incarnation"] != boot {
                bail!(
                    "The selected instance or service changed. No desktop request was dispatched."
                )
            }
        }
        Ok(Self {
            instance_id: instance_id.to_owned(),
            reader: Some(reader),
            writer: Some(writer),
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub async fn request(&mut self, request: &ControlRequest) -> Result<ControlResponse> {
        let response = match self.request_raw(request).await {
            Ok(response) => response,
            Err(error) => {
                self.poison();
                return Err(error);
            }
        };
        Self::require_success(response)
    }

    pub(crate) async fn stop_before(
        &mut self,
        deadline: tokio::time::Instant,
        installation: Option<crate::service::InstalledStopBinding>,
    ) -> Result<()> {
        let request = match installation {
            Some(binding) => ControlRequest::StopInstalled { binding },
            None => ControlRequest::Stop { drain: true },
        };
        let result = tokio::time::timeout_at(deadline, self.request_raw(&request)).await;
        self.poison();
        let response = result.context("Stop reply timed out. Shutdown is unconfirmed.")??;
        if !response.ok {
            bail!("Stop was refused: {}", response.error.unwrap_or_default());
        }
        Ok(())
    }

    /// Uses a deadline only for callers whose interactive terminal state must
    /// remain recoverable. A timed-out request may have left either side in
    /// the middle of a frame, so both socket halves are dropped before the
    /// error is returned and this connection can never be reused.
    pub async fn request_with_timeout(
        &mut self,
        request: &ControlRequest,
        timeout: std::time::Duration,
    ) -> Result<ControlResponse> {
        let response = match tokio::time::timeout(timeout, self.request_raw(request)).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                self.poison();
                return Err(error);
            }
            Err(_) => {
                self.poison();
                bail!(
                    "control attachment request timed out after {} ms",
                    timeout.as_millis()
                )
            }
        };
        if response.input_held(request) {
            return Err(InputHeld.into());
        }
        Self::require_success(response)
    }

    fn poison(&mut self) {
        self.reader.take();
        self.writer.take();
    }

    pub fn is_poisoned(&self) -> bool {
        self.reader.is_none() || self.writer.is_none()
    }

    async fn request_raw(&mut self, request: &ControlRequest) -> Result<ControlResponse> {
        let encoded = if matches!(request, ControlRequest::Desktop { .. }) {
            let request = request.clone();
            tokio::task::spawn_blocking(move || serde_json::to_vec(&request)).await??
        } else {
            serde_json::to_vec(request)?
        };
        if encoded.len() > MAX_CONTROL_REQUEST_BYTES {
            bail!("control request exceeds the 1 MiB message limit")
        }
        self.writer
            .as_mut()
            .ok_or_else(|| anyhow!("control connection is unavailable after a request failure"))?
            .write_all(&encoded)
            .await?;
        self.writer
            .as_mut()
            .ok_or_else(|| anyhow!("control connection is unavailable after a request failure"))?
            .write_all(b"\n")
            .await?;
        let Some(line) = read_control_message(
            self.reader.as_mut().ok_or_else(|| {
                anyhow!("control connection is unavailable after a request failure")
            })?,
            MAX_CONTROL_RESPONSE_BYTES,
            "control response",
        )
        .await?
        else {
            bail!("control connection closed before its response")
        };
        if matches!(request, ControlRequest::DesktopWorkspace) {
            return tokio::task::spawn_blocking(move || decode_workspace_response(&line))
                .await
                .context("join workspace response decoding")?;
        }
        if matches!(request, ControlRequest::Desktop { .. }) {
            return tokio::task::spawn_blocking(move || serde_json::from_slice(&line))
                .await?
                .context("decode desktop response");
        }
        let response: ControlResponse = serde_json::from_slice(&line)?;
        if matches!(request, ControlRequest::AttachmentSendInput { .. })
            && (!response.ok || response.error.is_some())
        {
            let envelope: serde_json::Value = serde_json::from_slice(&line)?;
            if response.ok || envelope.as_object().is_none_or(|fields| fields.len() != 3) {
                bail!("Unexpected input reply. Check Watch before typing again.")
            }
        }
        Ok(response)
    }

    fn require_success(response: ControlResponse) -> Result<ControlResponse> {
        if !response.ok {
            bail!(
                "{}",
                response
                    .error
                    .unwrap_or_else(|| "control operation failed".to_owned())
            )
        }
        Ok(response)
    }
}
