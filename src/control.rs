use crate::diagnostics::baseline::Stage;
use crate::domain::{
    AttachmentBinding, CapabilityProofInput, CmuxAttachmentControlDisposition, CmuxAttachmentMode,
    FunctionalCapabilityProofInput, HumanCommand, PeerProcessIdentity,
    ProviderValidationPreviewRequest, ProviderValidationStartRequest, RoleKind,
    ValidationLaunchRequest, WorkflowCommand, WorkflowValidationRequest,
};
use crate::operations::Application;
use crate::protocol::{self, ClientKind, Declaration, Hello};
use crate::transcript;
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, OwnedSemaphorePermit, TryAcquireError};

mod application_reads;
mod connection;

pub(crate) use application_reads::{
    DesktopRelease, ReaderConnection, ReaderFailure, ReaderReply, ReaderRequest, VerifiedPeer,
    MAX_READER_REQUEST_BYTES,
};

// Bounds apply to JSON payload bytes; the newline is framing.
pub(crate) const MAX_CONTROL_REQUEST_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_CONTROL_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
// Healthy attachment polling occurs every 50 ms. This deadline leaves ample
// scheduling room while ensuring a silent authenticated peer cannot retain a
// live route or input lease indefinitely.
const CONTROL_IDLE_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(90);
const CONTROL_WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
// One additional accepted socket can wait for a handler, before peer admission.
const MAX_CONTROL_CONNECTIONS: usize = 64;
// Quit reuses Status for Stop, and Watch may return to the main queue before Attach.
const IDLE_RELEASE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

fn deserialize_legacy_capability_proof<'de, D>(
    deserializer: D,
) -> Result<CapabilityProofInput, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if crate::domain::QualificationContract::from_record(&value)
        .map_err(serde::de::Error::custom)?
        != crate::domain::QualificationContract::Legacy
    {
        return Err(serde::de::Error::custom(
            "functional proof requires its explicit control variant",
        ));
    }
    serde_json::from_value(value).map_err(serde::de::Error::custom)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopRequest {
    pub(crate) incarnation: String,
    pub(crate) method: String,
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) body: serde_json::Value,
}

impl DesktopRequest {
    fn queue_full(&self, instance_key: &str) -> Result<ControlResponse> {
        if self.path == "/api/chat/command" && self.body["kind"] == "close" {
            return self.unsent_close(instance_key).context(ControlQueueFull);
        }
        // Match the desktop journal's operation binding. This refusal covers
        // only this attempt, never a previous submission of the same ID.
        let source = match (self.path.as_str(), self.body["kind"].as_str()) {
            ("/api/operation", Some("workflow")) => &self.body["command"],
            ("/api/knowledge/command", Some("mutate"))
            | ("/api/command", Some("prepare_next_run_knowledge")) => &self.body["request"],
            _ => &self.body,
        };
        let mut body = serde_json::json!({"error":ControlQueueFull.to_string()});
        let mut status = 503;
        if self.method == "POST" {
            if let Some(id) = source["operation_id"]
                .as_str()
                .filter(|id| !id.trim().is_empty() && id.len() <= 128)
            {
                body["operation_id"] = id.into();
                body["outcome_unknown"] = false.into();
                status = 409;
            }
        }
        ControlResponse::success(serde_json::json!({
            "instance_key":instance_key, "incarnation":self.incarnation, "status":status, "body":body
        }))
    }

    // Only echo the caller's binding. This says nothing about previous attempts.
    pub(crate) fn unsent_close(&self, instance_key: &str) -> Option<ControlResponse> {
        if self.method != "POST"
            || self.path != "/api/chat/command"
            || uuid::Uuid::parse_str(&self.incarnation).is_err()
        {
            return None;
        }
        let operation = crate::chat::close_operation_id(&self.body)?;
        Some(ControlResponse {
            ok: true,
            result: serde_json::json!({
                "instance_key":instance_key, "incarnation":self.incarnation, "status":409,
                "body":{
                    "operation_id":operation, "outcome_unknown":false,
                    "error":"This attempt did not submit Close. Refresh and check the chat."
                }
            }),
            error: None,
        })
    }
}

fn notice_ack<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<String>, D::Error> {
    String::deserialize(decoder).map(Some)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlRequest {
    Status,
    AttentionSnapshot,
    DesktopWorkspace,
    Desktop {
        instance_key: String,
        request: DesktopRequest,
    },
    PairCmux,
    RestartPreview,
    Stop {
        drain: bool,
    },
    StopInstalled {
        binding: crate::service::InstalledStopBinding,
    },
    DrainWorkspace {
        operation_id: uuid::Uuid,
        instance_key: String,
        boot_id: String,
        generation: Option<String>,
        revision: Option<u64>,
    },
    CapabilityLaunch {
        request: ValidationLaunchRequest,
    },
    CapabilityWorkflowLaunch {
        request: WorkflowValidationRequest,
    },
    CapabilityList,
    CapabilityInspect {
        session_id: String,
    },
    CapabilityTranscript {
        session_id: String,
        after_epoch: Option<String>,
        after_sequence: u64,
        limit_bytes: usize,
    },
    CapabilityAcquireInput {
        session_id: String,
        owner_id: String,
        seconds: i64,
    },
    CapabilityRenewInput {
        session_id: String,
        lease: String,
        seconds: i64,
    },
    CapabilityTakeoverInput {
        session_id: String,
        owner_id: String,
        seconds: i64,
    },
    CapabilitySendInput {
        session_id: String,
        lease: String,
        data_base64: String,
    },
    CapabilityReleaseInput {
        session_id: String,
        lease: String,
    },
    CapabilityResize {
        session_id: String,
        lease: String,
        rows: u16,
        cols: u16,
    },
    Attach {
        session_id: String,
        owner_id: String,
        seconds: i64,
        #[serde(default)]
        takeover: bool,
        /// Watch attachments read the exact transcript binding but never ask
        /// for input ownership. The default preserves manual CLI attach
        /// compatibility, where an operator is intentionally requesting
        /// control unless another lease is already active.
        #[serde(default)]
        view_only: bool,
        /// A dashboard-created cmux attachment supplies the immutable binding
        /// it was routed for. The service compares it at connection time;
        /// route lookup alone is never sufficient.
        #[serde(default)]
        expected_binding: Option<AttachmentBinding>,
        #[serde(default)]
        cmux_route_id: Option<String>,
        /// The persistent mode-neutral protocol never accepts a migration-024
        /// route ID.  It starts view-only and learns later keyboard intent over
        /// this same authenticated connection.
        #[serde(default)]
        cmux_surface_route_id: Option<String>,
        #[serde(default)]
        cmux_binding_revision: Option<i64>,
    },
    /// The dashboard-created attach executable could not prove its immutable
    /// binding at connect time. Record only that route failure; this neither
    /// restarts the provider nor makes a surface an authority.
    CmuxAttachmentFailed {
        route_id: String,
        binding: AttachmentBinding,
    },
    /// New-protocol launch failure.  This is deliberately distinct from the
    /// migration-024 route report so a legacy route can never be adopted.
    CmuxSessionSurfaceFailed {
        surface_route_id: String,
        binding: AttachmentBinding,
        binding_revision: i64,
    },
    AttachmentTranscript {
        after_epoch: Option<String>,
        after_sequence: u64,
        limit_bytes: usize,
    },
    AttachmentRenew {
        seconds: i64,
    },
    /// Applies a browser-authored desired revision on this connection only.
    /// No lease material is accepted or returned.
    AttachmentControlSync,
    AttachmentSendInput {
        data_base64: String,
        #[serde(
            default,
            deserialize_with = "notice_ack",
            skip_serializing_if = "Option::is_none"
        )]
        withheld_notice_ack: Option<String>,
    },
    AttachmentResize {
        rows: u16,
        cols: u16,
    },
    AttachmentDetach {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        return_keyboard: bool,
    },
    CapabilityInterrupt {
        session_id: String,
    },
    CapabilityResume {
        session_id: String,
        prompt: String,
    },
    CapabilityRecordProof {
        #[serde(deserialize_with = "deserialize_legacy_capability_proof")]
        proof: CapabilityProofInput,
    },
    CapabilityRecordFunctionalProof {
        proof: FunctionalCapabilityProofInput,
    },
    HumanCommand {
        command: HumanCommand,
    },
    SchedulerRunOnce,
    SnapshotFreeze {
        attempt_id: String,
        snapshot_kind: String,
    },
    SnapshotVerify {
        snapshot_id: String,
    },
    RoleDispatch {
        attempt_id: String,
        role: RoleKind,
        #[serde(default)]
        lane: Option<String>,
        prompt: String,
    },
    TripSetupDispatch {
        attempt_id: String,
        role: RoleKind,
    },
    RoleSwitchFinish {
        intent_id: String,
    },
    RoleResume {
        session_id: String,
        prompt: String,
    },
    RestartResume {
        operation_id: String,
        session_ids: Option<Vec<String>>,
    },
    RoleSwitchRequest {
        operation_id: String,
        attempt_id: String,
        role: String,
        old_generation_id: String,
        settings_revision: i64,
        snapshot_id: String,
        handoff: serde_json::Value,
        expected_task_version: i64,
    },
    GuidanceDeliver {
        guidance_id: String,
    },
    State,
    TaskRecoveryBindings {
        task_id: String,
    },
    Diagnostics {
        limit: usize,
    },
    CheckRun {
        attempt_id: String,
        #[serde(default)]
        suite_name: Option<String>,
        #[serde(default)]
        check_id: Option<String>,
    },
    LegacyPreview {
        source: std::path::PathBuf,
    },
    LegacyImport {
        operation_id: String,
        project_id: String,
        expected_project_version: i64,
        source: std::path::PathBuf,
        expected_source_hash: String,
    },
    /// Used only by `agentpane history`: resolves a current history view to
    /// its generated export. It never attaches, resumes or acquires input.
    HistoryExport {
        view_id: String,
    },
    ProviderValidationPreview {
        request: ProviderValidationPreviewRequest,
    },
    ProviderValidationStart {
        request: ProviderValidationStartRequest,
    },
    ProviderValidationReconcile {
        request: ProviderValidationStartRequest,
    },
    ProviderValidationInspect {
        batch_id: String,
    },
    ProviderValidationCancel {
        batch_id: String,
    },
    WorkflowCommand {
        command: WorkflowCommand,
    },
    ChatPlanStatus {
        query: crate::domain::ChatPlanQuery,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlResponse {
    pub ok: bool,
    pub result: serde_json::Value,
    pub error: Option<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("Input paused. Nothing was sent. Check the latest output before typing again.")]
pub(crate) struct InputHeld;

impl ControlResponse {
    fn input_held(&self, request: &ControlRequest) -> bool {
        !self.ok
            && self.result == serde_json::json!({"written": 0})
            && self
                .error
                .as_ref()
                .is_some_and(|text| !text.trim().is_empty())
            && matches!(request, ControlRequest::AttachmentSendInput { data_base64, .. }
                if base64::engine::general_purpose::STANDARD.decode(data_base64)
                    .is_ok_and(|bytes| !bytes.is_empty()))
    }

    fn success<T: Serialize>(value: T) -> Result<Self> {
        Ok(Self {
            ok: true,
            result: serde_json::to_value(value)?,
            error: None,
        })
    }
    fn failure(error: anyhow::Error) -> Self {
        Self {
            ok: false,
            result: serde_json::Value::Null,
            error: Some(format!("{error:#}")),
        }
    }
}

pub struct ControlConnection {
    instance_id: String,
    reader: Option<BufReader<OwnedReadHalf>>,
    writer: Option<OwnedWriteHalf>,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "The service may be older or may have closed the connection. {}",
    protocol::GUIDANCE
)]
pub(crate) struct MissingHello;

fn decode_workspace_response(line: &[u8]) -> Result<ControlResponse> {
    let response: ControlResponse =
        serde_json::from_slice(line).context("decode workspace response")?;
    // Earlier native_companion_v1 services reject unknown request kinds and close the socket.
    if !response.ok && response.error.as_deref() == Some("malformed control request") {
        bail!("This service does not support the native workspace. Stop the old service when idle, then choose Update service in AgentPane.")
    }
    Ok(response)
}

struct ConnectionAttachment {
    output: AttachmentOutput,
    binding: AttachmentBinding,
    owner_id: String,
    lease: Option<String>,
    cmux_route_id: Option<String>,
    cmux_surface_route_id: Option<String>,
    cmux_binding_revision: Option<i64>,
}

struct ConnectionState {
    admission: Option<PeerAdmissionProof>,
    peer_identity: PeerProcessIdentity,
    attachment: Option<ConnectionAttachment>,
}

// Connection-local observation survives a resize or Hold. Permission to type
// does not. A lost page can be requested again from its original cursor.
#[derive(Default)]
struct AttachmentOutput {
    replay: Option<transcript::AttachmentCursor>,
    progress: OutputProgress,
    permit: Option<OutputPermit>,
    synced_revision: Option<i64>,
}

#[derive(Default)]
enum OutputProgress {
    #[default]
    Initial,
    ReadOnly,
    Observed {
        binding: AttachmentBinding,
        stamp: transcript::AttachmentStamp,
        after: u64,
        next: u64,
        needed_at_start: bool,
        needs_output: bool,
        idle_loss: bool,
        clean: bool,
    },
    Stale,
}

struct OutputPermit {
    lease_hash: Option<String>,
    revision: Option<i64>,
    notice: Option<String>,
    armed: bool,
}

impl AttachmentOutput {
    fn evidence<'a>(
        &'a self,
        binding: &AttachmentBinding,
        lease: &str,
        control: Option<crate::store::CmuxControl<'_>>,
        acknowledged: Option<&'a str>,
    ) -> crate::supervisor::InputEvidence<'a> {
        let permit = self.permit.as_ref().filter(|permit| {
            permit.armed
                && permit.revision == control.map(|c| c.directive.desired_revision)
                && permit
                    .lease_hash
                    .as_ref()
                    .is_some_and(|hash| *hash == crate::auth::hash_secret(lease))
        });
        let stamp = match &self.progress {
            OutputProgress::Observed {
                binding: observed,
                stamp,
                ..
            } if binding == observed && permit.is_some() => Some(stamp),
            _ => None,
        };
        crate::supervisor::InputEvidence {
            stamp,
            notice: permit.and_then(|p| p.notice.as_deref()),
            acknowledged,
        }
    }
}

impl ConnectionAttachment {
    fn poll(
        &mut self,
        app: &Application,
        epoch: Option<&str>,
        after: u64,
        limit: usize,
    ) -> Result<ControlResponse> {
        let previous = std::mem::replace(&mut self.output.progress, OutputProgress::Stale);
        let mut replay = self.output.replay.take();
        let prior = self.output.permit.take();
        if matches!(previous, OutputProgress::Stale) {
            bail!("Terminal output can no longer be verified. Reconnect and replay from the start.")
        }
        let binding = &self.binding;
        let poll = app
            .supervisor
            .attachment_poll(binding, epoch, after, limit, &mut replay)?;
        let page = poll.page;
        let Some(stamp) = poll.stamp else {
            // Failed and retired readers retain their authorized read-only drain.
            let response = ControlResponse::success(page)?;
            self.output.replay = replay;
            self.output.progress = OutputProgress::ReadOnly;
            return Ok(response);
        };
        let gap = page.frames.iter().any(|frame| frame.gap);
        let idle_loss = gap && page.next_sequence == after && !page.has_more;
        let needed_at_start = match previous {
            OutputProgress::Initial if after == 0 => true,
            OutputProgress::Observed {
                binding: observed,
                stamp: last,
                after: start,
                next,
                needed_at_start,
                needs_output,
                idle_loss: previous_loss,
                clean,
            } if observed == *binding && (after == start || after == next) => {
                // A repair may introduce the first gap. A second lineage
                // cannot inherit an indistinguishable outstanding warning.
                let first_loss = clean && after == next && gap && stamp.same_writer(&last);
                let retained = stamp.compacted_since(&last) && !(previous_loss && idle_loss);
                if !stamp.continues(&last) && !retained && !first_loss {
                    bail!("Terminal output changed. Reopen Watch and replay the output.")
                }
                if after == next {
                    needs_output
                } else {
                    needed_at_start
                }
            }
            _ => bail!("Terminal attachment changed. Reopen Watch and replay the output."),
        };
        let needs_output = page.frames.iter().fold(needed_at_start, |waiting, frame| {
            frame.gap || (waiting && frame.data.is_empty())
        });
        let next = page.next_sequence;
        let clean = !needs_output && !gap && !page.has_more && next == stamp.tip;
        let private = poll.private_output && stamp.tip == 0;
        self.output.replay = replay;
        self.output.progress = OutputProgress::Observed {
            binding: binding.clone(),
            stamp,
            after,
            next,
            needed_at_start,
            needs_output,
            idle_loss,
            clean,
        };
        let mut response = ControlResponse::success(page)?;
        if !clean && !private {
            return Ok(response);
        }
        let revision = if let Some(surface) = &self.cmux_surface_route_id {
            let directive = app.store.cmux_attachment_control_directive(
                surface,
                app.service_boot_id(),
                binding,
                self.cmux_binding_revision
                    .context("Missing cmux binding revision")?,
            )?;
            if !matches!(
                directive.disposition,
                CmuxAttachmentControlDisposition::Apply
            ) || directive.desired_revision != directive.applied_revision
                || (directive.actual_input_state == "control") != self.lease.is_some()
            {
                return Ok(response);
            }
            Some(directive.desired_revision)
        } else {
            None
        };
        let lease_hash = self.lease.as_deref().map(crate::auth::hash_secret);
        let notice = private.then(|| {
            prior
                .filter(|p| p.lease_hash == lease_hash && p.revision == revision)
                .and_then(|p| p.notice)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        });
        if let Some(id) = &notice {
            response.result["withheld_notice_id"] = id.clone().into();
        }
        self.output.permit = Some(OutputPermit {
            lease_hash,
            revision,
            notice,
            armed: revision == self.output.synced_revision,
        });
        Ok(response)
    }
}

fn release_claimed_cmux_route(app: &Application, route_id: &str, binding: &AttachmentBinding) {
    let _ = app
        .store
        .mark_cmux_attachment_ended(route_id, app.service_boot_id(), binding);
}

fn release_attachment_lease(app: &Application, binding: &AttachmentBinding, lease: &str) {
    if app
        .supervisor
        .release_attachment_input(binding, lease)
        .is_err()
    {
        // Disconnect may outlive the handle. The conditional release ignores
        // a replacement lease without treating cleanup as operator handback.
        let _ = app.store.release_input_lease(&binding.session_id, lease);
    }
}

impl ConnectionState {
    fn admit_request(&self, negotiated: &Declaration, request: &ControlRequest) -> Result<()> {
        if !control_request_allowed(negotiated.client_kind, request) {
            if negotiated.client_kind == ClientKind::SharedReader {
                bail!("Shared readers may only use shared read requests")
            }
            bail!("Attachment clients may only use attachment requests")
        }
        if (matches!(request, ControlRequest::ChatPlanStatus { .. })
            || matches!(request, ControlRequest::WorkflowCommand { command } if command.chat_plan_thread().is_some()))
            && (negotiated.client_kind != ClientKind::HumanCli
                || self.attachment.is_some()
                || !negotiated
                    .required_features
                    .iter()
                    .any(|f| f == "control_requests_v1"))
        {
            bail!("Chat plans require an unattached human control connection.")
        }
        if matches!(
            request,
            ControlRequest::AttentionSnapshot
                | ControlRequest::DesktopWorkspace
                | ControlRequest::Desktop { .. }
                | ControlRequest::PairCmux
                | ControlRequest::StopInstalled { .. }
                | ControlRequest::DrainWorkspace { .. }
        ) && (negotiated.client_kind != ClientKind::HumanCli
            || !negotiated
                .required_features
                .iter()
                .any(|feature| feature == protocol::NATIVE_COMPANION_FEATURE))
        {
            bail!("This request requires native_companion_v1 negotiation")
        }
        // Blocking dispatch retains the peer proof but discards attachment state.
        if matches!(request, ControlRequest::DesktopWorkspace) && self.attachment.is_some() {
            bail!("An attached connection cannot read the native workspace")
        }
        if matches!(request, ControlRequest::Desktop { .. }) {
            if !negotiated
                .required_features
                .iter()
                .any(|f| f == protocol::DESKTOP_FEATURE)
            {
                bail!("This request requires native_desktop_v1 negotiation")
            }
            if self.attachment.is_some() {
                bail!("An attached connection cannot use desktop operations")
            }
        }
        let decides_reads = matches!(request, ControlRequest::Desktop { request, .. }
            if request.path == application_reads::ADMIN_PATH);
        if decides_reads != negotiated.declares_exactly(protocol::READ_ADMIN_FEATURES) {
            bail!("Read access decisions require their own read_admin_v1 connection")
        }
        Ok(())
    }

    fn native_peer(&mut self, app: &Application, purpose: Stage) -> Result<()> {
        let proof = self
            .admission
            .as_mut()
            .context("Native requests require the retained macOS audit-token admission proof")?;
        proof.revalidate_after_inventory()?;
        admit_human_control(
            proof.identity.clone(),
            |peer| app.supervisor.peer_is_managed_for(peer, purpose),
            || proof.revalidate_after_inventory(),
            |_| Ok(()),
        )
    }

    fn attachment(&self) -> Result<&ConnectionAttachment> {
        self.attachment
            .as_ref()
            .ok_or_else(|| anyhow!("attach to a session before using attachment operations"))
    }

    fn lease(&self) -> Result<(&AttachmentBinding, &str)> {
        let attachment = self.attachment()?;
        let lease = attachment.lease.as_deref().ok_or_else(|| {
            anyhow!("this attachment is view-only; reconnect with --takeover to request input ownership")
        })?;
        Ok((&attachment.binding, lease))
    }

    fn release_attachment(&mut self, app: &Application) {
        let Some(attachment) = self.attachment.take() else {
            return;
        };
        if let Some(lease) = attachment.lease {
            release_attachment_lease(app, &attachment.binding, &lease);
        }
        if let (Some(surface_route_id), Some(binding_revision)) = (
            attachment.cmux_surface_route_id.as_deref(),
            attachment.cmux_binding_revision,
        ) {
            let _ = app.store.mark_cmux_session_surface_ended(
                surface_route_id,
                app.service_boot_id(),
                &attachment.binding,
                binding_revision,
            );
        }
        if let Some(route_id) = attachment.cmux_route_id {
            let _ = app.store.mark_cmux_attachment_ended(
                &route_id,
                app.service_boot_id(),
                &attachment.binding,
            );
        }
    }
}

fn persistent_attachment_parts(
    connection: &ConnectionState,
) -> Result<(AttachmentBinding, String, String, i64)> {
    let attachment = connection.attachment()?;
    let surface_route_id = attachment.cmux_surface_route_id.clone().ok_or_else(|| {
        anyhow!("attachment control sync is available only to a persistent cmux surface")
    })?;
    let binding_revision = attachment
        .cmux_binding_revision
        .ok_or_else(|| anyhow!("persistent cmux attachment has no binding revision"))?;
    Ok((
        attachment.binding.clone(),
        attachment.owner_id.clone(),
        surface_route_id,
        binding_revision,
    ))
}

fn clear_connection_lease(app: &Application, connection: &mut ConnectionState) {
    let released = connection.attachment.as_mut().and_then(|attachment| {
        attachment
            .lease
            .take()
            .map(|lease| (attachment.binding.clone(), lease))
    });
    if let Some((binding, lease)) = released {
        release_attachment_lease(app, &binding, &lease);
    }
}

fn clear_and_reconcile_persistent_lease(
    app: &Application,
    connection: &mut ConnectionState,
    reason: &str,
) {
    let Ok((binding, owner, surface, revision)) = persistent_attachment_parts(connection) else {
        return;
    };
    let Some(attachment) = connection.attachment.as_mut() else {
        return;
    };
    let Some(lease) = attachment.lease.as_deref() else {
        return;
    };
    if let Ok(true) = app.supervisor.release_rejected_cmux_input(
        &binding,
        &owner,
        lease,
        &surface,
        app.service_boot_id(),
        revision,
        reason,
    ) {
        attachment.lease = None;
    }
}

fn persistent_sync_payload(
    surface: &crate::domain::CmuxSessionSurface,
    message: &str,
) -> serde_json::Value {
    let state = if matches!(surface.surface_state.as_str(), "opening" | "unknown")
        && surface.attachment_state == "live"
    {
        "unknown_live"
    } else if surface.surface_state != "open" || surface.attachment_state != "live" {
        "retired"
    } else if surface.applied_revision != surface.control_revision {
        "view_only"
    } else if surface.actual_input_state == "control" {
        "control"
    } else if surface.actual_input_state == "blocked" {
        "blocked"
    } else {
        "view_only"
    };
    serde_json::json!({
        "state": state,
        "message": message,
        "surface_route_id": surface.id,
        "binding_revision": surface.binding_revision,
        "desired_input_state": surface.desired_input_state,
        "actual_input_state": surface.actual_input_state,
        "control_revision": surface.control_revision,
        "applied_revision": surface.applied_revision,
    })
}

fn current_persistent_surface(
    app: &Application,
    surface_route_id: &str,
) -> Result<crate::domain::CmuxSessionSurface> {
    app.store.cmux_session_surface(surface_route_id)
}

fn return_persistent_input(
    app: &Application,
    connection: &mut ConnectionState,
    control: crate::store::CmuxControl<'_>,
) -> Result<()> {
    let d = control.directive;
    // A missing lease can fail before the store checks the directive. Failure
    // recording must never settle a pending Take request.
    if d.actual_input_state != "control"
        || (d.desired_input_state == "control" && d.desired_revision != d.applied_revision)
    {
        return Err(crate::store::CmuxControlChanged.into());
    }
    let attachment = connection
        .attachment
        .as_mut()
        .context("Missing attachment")?;
    let returned = app.supervisor.return_bound_input(
        &attachment.binding,
        &mut attachment.lease,
        Some(control),
    );
    if let Err(error) = &returned {
        if !error.is::<crate::store::CmuxControlChanged>()
            && control.record_failed_handback(&app.store, attachment.lease.as_deref())?
        {
            attachment.lease = None;
        }
    }
    returned
}

fn apply_persistent_input(
    app: &Application,
    connection: &mut ConnectionState,
    control: crate::store::CmuxControl<'_>,
) -> Result<&'static str> {
    let d = control.directive;
    if d.applied_revision == d.desired_revision {
        if d.actual_input_state != "control" {
            return Ok("The current keyboard-control revision was already applied.");
        }
        if d.desired_input_state != "control" {
            return Err(crate::store::CmuxControlChanged.into());
        }
        if connection.attachment()?.lease.is_none() {
            control.acknowledge(&app.store, "view_only", Some("Keyboard lease is missing."))?;
            return Err(crate::store::InputLeaseLost.into());
        }
    }
    if d.desired_input_state == "view_only" {
        if d.actual_input_state != "control" {
            control.acknowledge(&app.store, "view_only", None)?;
        } else {
            return_persistent_input(app, connection, control)?;
        }
        return Ok("Keyboard control is released on this authenticated attachment; the terminal remains view-only.");
    }
    if let Some(lease) = connection.attachment()?.lease.as_deref() {
        if let Err(error) = control.retain(&app.store, lease) {
            if error.is::<crate::store::InputLeaseLost>() {
                if let Some(attachment) = connection.attachment.as_mut() {
                    attachment.lease = None;
                }
                if d.applied_revision == d.desired_revision {
                    control.acknowledge(&app.store, "view_only", Some("Keyboard lease ended."))?;
                }
            }
            return Err(error);
        }
        return Ok("Keyboard control is active on this authenticated attachment.");
    }
    match app.supervisor.acquire_input_for(
        crate::store::InputLeasePurpose::Persistent(control),
        &control.binding.session_id,
        control.owner,
        30,
    ) {
        Ok((lease, _)) => {
            if let Some(attachment) = connection.attachment.as_mut() {
                attachment.lease = Some(lease);
            }
            Ok("Keyboard control is active on this authenticated attachment.")
        }
        Err(error) if error.is::<crate::store::CmuxControlChanged>() => Err(error),
        Err(error) => {
            let blocked = app
                .store
                .active_input_lease_owner(&control.binding.session_id)?
                .is_some();
            control.acknowledge(
                &app.store,
                if blocked { "blocked" } else { "view_only" },
                Some(&format!(
                    "keyboard-control acquire was not applied: {error:#}"
                )),
            )?;
            Ok(if blocked {
                "Another terminal has keyboard control. Release control there, detach that terminal, or wait for the lease to expire before choosing Take keyboard control again. No takeover was attempted."
            } else {
                "Keyboard control could not be acquired. This revision is applied view-only and will not retry automatically; submit a new explicit Take request after resolving the condition."
            })
        }
    }
}

fn with_attachment_input<T>(
    app: &Application,
    connection: &mut ConnectionState,
    operation: impl FnOnce(
        &AttachmentBinding,
        &str,
        Option<crate::store::CmuxControl<'_>>,
        &AttachmentOutput,
    ) -> Result<T>,
) -> Result<T> {
    let attachment = connection.attachment()?;
    let Some(surface) = attachment.cmux_surface_route_id.as_deref() else {
        let (binding, lease) = connection.lease()?;
        let result = operation(binding, lease, None, &attachment.output);
        if result.is_err() {
            if let Some(attachment) = &mut connection.attachment {
                attachment.output.permit = None;
            }
        }
        return result;
    };
    let result = (|| {
        let binding = &attachment.binding;
        let revision = attachment
            .cmux_binding_revision
            .context("Missing cmux binding revision")?;
        let boot = app.service_boot_id();
        let directive = app
            .store
            .cmux_attachment_control_directive(surface, boot, binding, revision)?;
        let control = crate::store::CmuxControl {
            surface,
            boot,
            owner: &attachment.owner_id,
            binding,
            revision,
            directive: &directive,
        };
        control.require_control()?;
        if app.supervisor.establish_attachment(&binding.session_id)? != *binding {
            bail!("persistent cmux attachment binding is stale")
        }
        operation(
            binding,
            connection.lease()?.1,
            Some(control),
            &attachment.output,
        )
    })();
    if let Err(error) = &result {
        if let Some(attachment) = &mut connection.attachment {
            attachment.output.permit = None;
        }
        let reason = match error.downcast_ref::<crate::supervisor::TerminalEffectUncertain>() {
            Some(uncertain) => uncertain.to_string(),
            None => {
                "Keyboard operation refused. Check Watch before requesting control again.".into()
            }
        };
        clear_and_reconcile_persistent_lease(app, connection, &reason);
    }
    result
}

pub fn bind(app: &Application) -> Result<UnixListener> {
    remove_stale_socket(&app.paths.control_socket)?;
    let listener = UnixListener::bind(&app.paths.control_socket)
        .with_context(|| format!("bind control socket {}", app.paths.control_socket.display()))?;
    set_close_on_exec(listener.as_raw_fd())?;
    std::fs::set_permissions(
        &app.paths.control_socket,
        std::fs::Permissions::from_mode(0o600),
    )?;
    Ok(listener)
}

async fn accept_control_stream(listener: &UnixListener) -> Result<UnixStream> {
    let (stream, _) = listener.accept().await?;
    set_close_on_exec(stream.as_raw_fd())?;
    Ok(stream)
}

pub async fn serve_bound(
    app: Application,
    shutdown: watch::Sender<bool>,
    instance: serde_json::Value,
    listener: UnixListener,
) -> Result<()> {
    let mut stop = shutdown.subscribe();
    let mut connections = tokio::task::JoinSet::new();
    let (demand, _) = watch::channel(AtomicBool::new(false));
    let mut pending = None;
    let serving = loop {
        if *stop.borrow() {
            break Ok(());
        }
        let stream = tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() { break Ok(()) }
                continue
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    break Err(anyhow!("control connection task failed: {error}"));
                }
                let Some(stream) = pending.take() else { continue };
                demand.send_replace(AtomicBool::new(false));
                stream
            }
            accepted = accept_control_stream(&listener), if pending.is_none() => {
                match accepted {
                    Ok(stream) if connections.len() == MAX_CONTROL_CONNECTIONS => {
                        pending = Some(stream);
                        demand.send_replace(AtomicBool::new(true));
                        continue
                    }
                    Ok(stream) => stream,
                    Err(error) => break Err(error),
                }
            }
        };
        let release = demand.subscribe();
        let app = app.clone();
        let diagnostic_app = app.clone();
        let shutdown = shutdown.clone();
        let instance = instance.clone();
        connections.spawn(async move {
            if let Err(error) = handle(stream, app, shutdown, instance, release).await {
                tracing::warn!(error = %error, "control request failed");
                if let Err(sink_error) = diagnostic_app.diagnostics.record(
                    "warn",
                    "control.ipc.rejected",
                    "control",
                    "rejected",
                    None,
                    serde_json::json!({"cause": format!("{error:#}")}),
                ) {
                    let _ = crate::diagnostics::write_degraded_marker(
                        diagnostic_app.diagnostics.root(),
                        &format!("control IPC rejection log failed: {sink_error:#}"),
                    );
                }
            }
        });
    };
    app.close_permission_admission();
    demand.send_replace(AtomicBool::new(false));
    drop(pending);
    drop(listener);
    finish_control_connections(connections, &shutdown, serving).await
}

async fn finish_control_connections(
    mut connections: tokio::task::JoinSet<()>,
    shutdown: &watch::Sender<bool>,
    serving: Result<()>,
) -> Result<()> {
    if serving.is_err() {
        shutdown.send_replace(true);
    }
    // Stop can be signalled inside dispatch, before its response has been written.
    let mut failure = serving;
    while let Some(result) = connections.join_next().await {
        if let Err(error) = result {
            failure = Err(anyhow!(
                "control connection task failed during shutdown: {error}"
            ));
        }
    }
    failure
}

async fn handle(
    stream: UnixStream,
    app: Application,
    shutdown: watch::Sender<bool>,
    instance: serde_json::Value,
    release: watch::Receiver<AtomicBool>,
) -> Result<()> {
    let admission_app = app.clone();
    let admission = Stage::ConnectionAdmission.start();
    let admitted = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut proof = peer_admission(&stream)?;
        let identity = admit_human_control(
            proof.identity.clone(),
            |peer| {
                admission_app
                    .supervisor
                    .peer_is_managed_for(peer, Stage::ConnectionInventory)
            },
            || proof.revalidate_after_inventory(),
            |peer| Ok(peer),
        )?;
        Ok((stream, proof, identity))
    })
    .await?;
    let (stream, peer_admission, peer_identity) = admission.result(admitted)?;
    let connection = ConnectionState {
        admission: Some(peer_admission),
        peer_identity,
        attachment: None,
    };
    serve_connection(
        stream,
        app,
        shutdown,
        instance,
        connection,
        release,
        CONTROL_IDLE_READ_DEADLINE,
    )
    .await
}

fn admit_human_control<T>(
    peer_identity: PeerProcessIdentity,
    classify_ancestry: impl FnOnce(&PeerProcessIdentity) -> Result<bool>,
    revalidate_kernel_generation: impl FnOnce() -> Result<()>,
    after_admission: impl FnOnce(PeerProcessIdentity) -> Result<T>,
) -> Result<T> {
    if classify_ancestry(&peer_identity)? {
        bail!("managed role processes and their descendants cannot use the user control channel")
    }
    revalidate_kernel_generation()
        .context("control peer kernel generation changed after ancestry validation")?;
    after_admission(peer_identity)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ControlWork {
    Ordinary,
    TaskStop,
    DesktopState,
    // Replies and ordered attachment work must survive a full intake queue.
    Required,
}

#[derive(Debug, thiserror::Error)]
#[error("The control queue is full. This attempt did not start. Refresh and check the request.")]
struct ControlQueueFull;

impl ControlWork {
    fn for_request(
        request: &ControlRequest,
        exact_fields: bool,
        negotiated: &Declaration,
        attached: bool,
    ) -> Self {
        match request {
            ControlRequest::Status
            | ControlRequest::AttentionSnapshot
            | ControlRequest::DesktopWorkspace
                if exact_fields
                    && !attached
                    && negotiated.client_kind == ClientKind::HumanCli
                    && negotiated
                        .required_features
                        .iter()
                        .any(|feature| feature == protocol::NATIVE_COMPANION_FEATURE) =>
            {
                Self::DesktopState
            }
            ControlRequest::Desktop { request, .. } if exact_fields => {
                match (request.method.as_str(), request.path.as_str()) {
                    ("GET", "/api/state") if request.body.is_null() => Self::DesktopState,
                    ("POST", "/api/command")
                        if request.body["kind"] == "control"
                            && exact_control_fields(&request.body)
                            && HumanCommand::deserialize(&request.body)
                                .is_ok_and(|command| is_task_stop(&command)) =>
                    {
                        Self::TaskStop
                    }
                    _ => Self::Ordinary,
                }
            }
            ControlRequest::HumanCommand { command } if exact_fields && is_task_stop(command) => {
                Self::TaskStop
            }
            ControlRequest::Attach { .. } => Self::Ordinary,
            ControlRequest::CapabilityReleaseInput { .. } => Self::Required,
            _ if control_request_allowed(ClientKind::Attachment, request) => Self::Required,
            _ => Self::Ordinary,
        }
    }

    async fn acquire(self, app: &Application) -> Result<OwnedSemaphorePermit> {
        let shared = &app.blocking_operations;
        let permit = match self {
            Self::TaskStop => Arc::clone(&app.task_stops).acquire_owned().await,
            Self::Required => Arc::clone(shared).acquire_owned().await,
            Self::Ordinary | Self::DesktopState => match Arc::clone(shared).try_acquire_owned() {
                Ok(permit) => return Ok(permit),
                Err(TryAcquireError::Closed) => {
                    bail!("blocking operation admission is unavailable")
                }
                Err(TryAcquireError::NoPermits) if self == Self::DesktopState => {
                    Arc::clone(&app.desktop_state_overflow)
                        .acquire_owned()
                        .await
                }
                Err(TryAcquireError::NoPermits) => {
                    let _waiting = app
                        .control_waiters
                        .try_acquire()
                        .map_err(|_| ControlQueueFull)?;
                    Arc::clone(shared).acquire_owned().await
                }
            },
        };
        permit.context("blocking operation admission is unavailable")
    }
}

struct Processing {
    work: ControlWork,
    approval: Option<watch::Receiver<bool>>,
    stop: Option<Arc<crate::operations::StopIntent>>,
}

impl Processing {
    fn new(app: &Application, work: ControlWork, approval: Option<watch::Receiver<bool>>) -> Self {
        Self {
            work,
            approval,
            stop: (work == ControlWork::TaskStop).then(|| app.task_stop_intent()),
        }
    }

    async fn acquire(
        &self,
        app: &Application,
    ) -> Result<(
        OwnedSemaphorePermit,
        Option<crate::operations::PermissionTurn>,
    )> {
        if let Some(stop) = &self.approval {
            let mut shutdown = stop.clone();
            let admitted = tokio::select! {
                biased;
                _ = shutdown.wait_for(|closed| *closed) => {
                    bail!("Permission admission ended. Check the outcome before continuing.")
                }
                result = app.permission_turn(true, || !*stop.borrow()) => result?,
            };
            let (permit, turn) = admitted.ok_or(ControlQueueFull)?;
            Ok((permit, Some(turn)))
        } else {
            Ok((self.work.acquire(app).await?, None))
        }
    }
}

// HumanCommand::Control has five required fields including kind, plus optional payload.
fn exact_control_fields(body: &serde_json::Value) -> bool {
    body.as_object()
        .is_some_and(|fields| fields.len() == 5 + usize::from(fields.contains_key("payload")))
}

fn is_task_stop(command: &HumanCommand) -> bool {
    matches!(command, HumanCommand::Control {
        operation_id, task_id, action, payload, ..
    } if matches!(action.as_str(), "pause_now" | "cancel")
        && !operation_id.trim().is_empty() && !task_id.trim().is_empty()
        && (payload.is_null() || payload.as_object().is_some_and(|fields| fields.is_empty())))
}

async fn run_attachment_operation<T: Send + 'static>(
    app: &Application,
    connection: &mut ConnectionState,
    work: ControlWork,
    operation: impl FnOnce(&Application, &mut ConnectionState) -> T + Send + 'static,
) -> Result<T> {
    let permit = Stage::AttachmentPermit
        .start()
        .result(work.acquire(app).await)?;
    run_on_connection(app, connection, move |app, connection| {
        let _permit = permit;
        operation(app, connection)
    })
    .await
}

async fn run_on_connection<T: Send + 'static>(
    app: &Application,
    connection: &mut ConnectionState,
    operation: impl FnOnce(&Application, &mut ConnectionState) -> T + Send + 'static,
) -> Result<T> {
    let app = app.clone();
    let mut worker = ConnectionState {
        admission: connection.admission.clone(),
        peer_identity: connection.peer_identity.clone(),
        attachment: connection.attachment.take(),
    };
    let (outcome, attachment) = tokio::task::spawn_blocking(move || {
        let outcome = operation(&app, &mut worker);
        (outcome, worker.attachment)
    })
    .await
    .context("join control connection operation")?;
    connection.attachment = attachment;
    Ok(outcome)
}

pub(crate) struct DesktopPeer<'a>(&'a PeerProcessIdentity);

impl DesktopPeer<'_> {
    pub(crate) fn identity(&self) -> &PeerProcessIdentity {
        self.0
    }
}

enum DesktopDispatch {
    Refused(Vec<u8>),
    Dispatched {
        instance_key: String,
        incarnation: String,
        response: axum::response::Response,
        reply_work: ControlWork,
        retained_permit: Option<OwnedSemaphorePermit>,
    },
}

async fn dispatch_desktop(
    app: &Application,
    connection: &mut ConnectionState,
    declaration: &Declaration,
    instance_key: String,
    request: DesktopRequest,
    processing: &Processing,
) -> Result<DesktopDispatch> {
    let work = processing.work;
    let stop = processing.stop.clone();
    let features = declaration.required_features.clone();
    let permit = match Stage::DesktopPrePermit
        .start()
        .result(processing.acquire(app).await)
    {
        Ok(permit) => Some(permit),
        Err(error) if error.is::<ControlQueueFull>() => None,
        Err(error) => return Err(error),
    };
    // On overflow only the peer and binding checks run under listener admission.
    run_on_connection(app, connection, move |app, connection| {
        let _stop = stop;
        if let Err(error) = connection.native_peer(app, Stage::DesktopPreInventory) {
            if error.is::<crate::supervisor::ProcessInventoryUnavailable>() {
                if let Some(refusal) = request.unsent_close(&instance_key) {
                    check_desktop_identity(app, &instance_key, &request.incarnation)?;
                    connection
                        .admission
                        .as_mut()
                        .context("Missing peer proof")?
                        .revalidate_after_inventory()?;
                    return Ok(DesktopDispatch::Refused(
                        encode_control_response(&refusal)?.0,
                    ));
                }
            }
            return Err(error);
        }
        check_desktop_identity(app, &instance_key, &request.incarnation)?;
        let Some(admission) = permit else {
            let refusal = request.queue_full(&instance_key)?;
            return Ok(DesktopDispatch::Refused(
                encode_control_response(&refusal)?.0,
            ));
        };
        let incarnation = request.incarnation.clone();
        let peer = DesktopPeer(&connection.peer_identity);
        let response = if request.path == application_reads::ADMIN_PATH {
            // The general desktop route also serves command-line helpers.
            let actor = VerifiedPeer::mac_app(app, connection.admission.as_ref());
            crate::server::desktop::decide_reads(app, peer, actor, request)
        } else {
            crate::server::desktop::authenticated(app, &features, request, peer)
        };
        let retained_permit = if work == ControlWork::DesktopState && admission.1.is_none() {
            Some(admission.0)
        } else {
            None
        };
        Ok(DesktopDispatch::Dispatched {
            instance_key,
            incarnation,
            response,
            reply_work: match work {
                ControlWork::Ordinary => ControlWork::Required,
                other => other,
            },
            retained_permit,
        })
    })
    .await?
}

async fn desktop_frame(
    app: &Application,
    connection: &mut ConnectionState,
    declaration: &Declaration,
    instance_key: String,
    request: DesktopRequest,
    processing: Processing,
) -> Result<(Vec<u8>, bool, Option<DesktopRelease>)> {
    let dispatch = dispatch_desktop(
        app,
        connection,
        declaration,
        instance_key,
        request,
        &processing,
    )
    .await?;
    let release = match &dispatch {
        DesktopDispatch::Dispatched { response, .. } => {
            response.extensions().get::<DesktopRelease>().cloned()
        }
        DesktopDispatch::Refused(_) => None,
    };
    let (frame, ok) = desktop_reply(app, connection, dispatch, processing.stop).await?;
    Ok((frame, ok, release))
}

// A buffered body completes on its first poll. A suspended body must not hold worker capacity.
async fn collect_desktop_body(
    body: axum::body::Body,
    mut permit: Option<OwnedSemaphorePermit>,
) -> Result<(axum::body::Bytes, Option<OwnedSemaphorePermit>)> {
    let mut collection = std::pin::pin!(axum::body::to_bytes(body, MAX_CONTROL_RESPONSE_BYTES));
    let bytes = std::future::poll_fn(|context| {
        let collected = std::future::Future::poll(collection.as_mut(), context);
        if collected.is_pending() {
            drop(permit.take());
        }
        collected
    })
    .await
    .context("Desktop response unavailable. Refresh and check the outcome before retrying.")?;
    Ok((bytes, permit))
}

async fn desktop_reply(
    app: &Application,
    connection: &mut ConnectionState,
    dispatch: DesktopDispatch,
    stop: Option<Arc<crate::operations::StopIntent>>,
) -> Result<(Vec<u8>, bool)> {
    let (instance_key, incarnation, response, work, retained_permit) = match dispatch {
        DesktopDispatch::Refused(frame) => return Ok((frame, false)),
        DesktopDispatch::Dispatched {
            instance_key,
            incarnation,
            response,
            reply_work,
            retained_permit,
        } => (
            instance_key,
            incarnation,
            response,
            reply_work,
            retained_permit,
        ),
    };
    let status = response.status().as_u16();
    let is_state_read = work == ControlWork::DesktopState;
    let (bytes, retained_permit) =
        collect_desktop_body(response.into_body(), retained_permit).await?;
    let post_permit = Stage::DesktopPostPermit.start();
    let permit = post_permit.result(match retained_permit {
        Some(permit) => Ok(permit),
        None => work.acquire(app).await,
    })?;
    run_on_connection(app, connection, move |app, connection| {
        let _stop = stop;
        let _permit = permit;
        let mut body: serde_json::Value = serde_json::from_slice(&bytes)
            .context("Invalid desktop response. Refresh and check the outcome before retrying.")?;
        // The optional hint must not push an otherwise complete reply over the frame limit.
        if is_state_read && bytes.len() > MAX_CONTROL_RESPONSE_BYTES - 4096 {
            if let Some(fields) = body.as_object_mut() {
                fields.remove("display_stamp");
            }
        }
        let mut result = serde_json::json!({
            "instance_key":instance_key, "incarnation":incarnation, "status":status,
        });
        result["body"] = body;
        let (frame, ok) = encode_control_response(&ControlResponse {
            ok: true,
            result,
            error: None,
        })?;
        check_desktop_identity(app, &instance_key, &incarnation)?;
        connection
            .native_peer(app, Stage::DesktopPostInventory)
            .context(
                "Desktop result unconfirmed. Refresh and check the outcome before retrying.",
            )?;
        Ok((frame, ok && (200..300).contains(&status)))
    })
    .await?
}

fn check_desktop_identity(app: &Application, key: &str, incarnation: &str) -> Result<()> {
    if app.paths.root_key() != key
        || app.service_boot_id() != incarnation
        || std::fs::canonicalize(&app.paths.root)? != app.paths.root
    {
        bail!("The selected instance or service changed. Refresh and check the outcome before retrying.")
    }
    Ok(())
}

fn decode_control_request(line: &[u8]) -> Result<(ControlRequest, bool, bool)> {
    let request = serde_json::from_slice(line).map_err(|_| {
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) {
            if value["kind"] == "hello" {
                return anyhow!("duplicate hello");
            }
            if value["kind"] == "attachment_send_input"
                && value.get("withheld_notice_ack").is_some()
            {
                return anyhow!(
                    "Cannot verify private typing. Reconnect with a matching AgentPane client."
                );
            }
        }
        anyhow!("malformed control request")
    })?;
    // Serde discards unknown envelope and CLI fields. Preserve compatibility
    // without giving extended requests access to reserved workers.
    let exact_fields = match &request {
        ControlRequest::Status
        | ControlRequest::AttentionSnapshot
        | ControlRequest::DesktopWorkspace => serde_json::from_slice::<serde_json::Value>(line)
            .is_ok_and(|frame| frame.as_object().is_some_and(|fields| fields.len() == 1)),
        ControlRequest::Desktop { request, .. }
            if request.path == "/api/state"
                || (request.path == "/api/command" && request.body["kind"] == "control") =>
        {
            serde_json::from_slice::<serde_json::Value>(line).is_ok_and(|frame| {
                frame.as_object().is_some_and(|fields| fields.len() == 3)
                    && frame["request"].get("body").is_some()
            })
        }
        ControlRequest::HumanCommand {
            command: HumanCommand::Control { .. },
        } => serde_json::from_slice::<serde_json::Value>(line).is_ok_and(|frame| {
            frame.as_object().is_some_and(|fields| fields.len() == 2)
                && exact_control_fields(&frame["command"])
        }),
        _ => false,
    };
    let approval = |command: &HumanCommand| {
        matches!(
            command,
            HumanCommand::DecidePermission {
                decision: crate::domain::PermissionDecision::AlwaysApprove,
                ..
            }
        )
    };
    // Match post_json's typed interpretation, including accepted extensions.
    let reusable = match &request {
        ControlRequest::HumanCommand { command } => approval(command),
        ControlRequest::Desktop { request, .. }
            if request.method == "POST"
                && request.path == "/api/command"
                && request.body.is_object() =>
        {
            serde_json::from_value(request.body.clone()).is_ok_and(|body| approval(&body))
        }
        _ => false,
    };
    Ok((request, exact_fields, reusable))
}

fn frame_stage(request: &ControlRequest, kind: ClientKind, work: ControlWork) -> Stage {
    match request {
        // Desktop background polling and human CLI status use the same declaration and frame.
        ControlRequest::Status => Stage::SharedStatusFrame,
        ControlRequest::Stop { drain: false } => Stage::ServiceStopFrame,
        ControlRequest::Stop { drain: true }
        | ControlRequest::StopInstalled { .. }
        | ControlRequest::DrainWorkspace { .. } => Stage::ServiceDrainFrame,
        ControlRequest::Desktop { .. } if work == ControlWork::TaskStop => Stage::DesktopStopFrame,
        ControlRequest::Desktop { .. }
        | ControlRequest::DesktopWorkspace
        | ControlRequest::AttentionSnapshot
        | ControlRequest::PairCmux => Stage::DesktopFrame,
        ControlRequest::HumanCommand { .. } if work == ControlWork::TaskStop => Stage::CliStopFrame,
        _ if kind == ClientKind::Attachment
            || control_request_allowed(ClientKind::Attachment, request) =>
        {
            Stage::AttachmentFrame
        }
        _ => Stage::CliFrame,
    }
}

async fn serve_connection(
    stream: UnixStream,
    app: Application,
    shutdown: watch::Sender<bool>,
    instance: serde_json::Value,
    mut connection: ConnectionState,
    mut release: watch::Receiver<AtomicBool>,
    idle_read_deadline: std::time::Duration,
) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut stop = shutdown.subscribe();
    let result = async {
        let writer = &mut writer;
        let first = tokio::time::timeout(
            idle_read_deadline,
            read_until_shutdown(
                &mut reader,
                &mut stop,
                &mut release,
                connection.attachment.is_none(),
                protocol::MAX_DECLARATION_BYTES,
                "control protocol declaration",
            ),
        )
        .await
        .map_err(|_| anyhow!("control connection idle read deadline expired"))?;
        let first = match first {
            Ok(first) => first,
            Err(_) => {
                let error = protocol::ProtocolError::new("malformed", None);
                let response =
                    serde_json::json!({"ok":false,"error":error.guidance,"protocol_error":error});
                write_protocol_response(writer, &response).await?;
                return Ok(());
            }
        };
        let Some(first) = first else {
            return Ok(());
        };
        let hello: std::result::Result<Hello, protocol::ProtocolError> =
            if first.len() > protocol::MAX_DECLARATION_BYTES {
                Err(protocol::ProtocolError::new("malformed", None))
            } else {
                serde_json::from_slice(&first).map_err(|_| {
                    let kind = serde_json::from_slice::<serde_json::Value>(&first)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("kind")
                                .and_then(|kind| kind.as_str())
                                .map(str::to_owned)
                        });
                    protocol::ProtocolError::new(
                        if kind.as_deref().is_some_and(|kind| kind != "hello") {
                            "missing"
                        } else {
                            "malformed"
                        },
                        None,
                    )
                })
            };
        let negotiation = hello.and_then(|hello| {
            if !matches!(
                hello.declaration.client_kind,
                ClientKind::HumanCli | ClientKind::Attachment | ClientKind::SharedReader
            ) {
                return Err(protocol::ProtocolError::new(
                    "wrong_client_kind",
                    Some(hello.declaration.generation),
                ));
            }
            protocol::validate(&hello.declaration, hello.declaration.client_kind)?;
            Ok(hello.declaration)
        });
        let negotiated = match negotiation {
            Ok(declaration) => {
                let kind = declaration.client_kind;
                let instance_id = instance
                    .get("instance_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                let public_id = if kind == ClientKind::SharedReader {
                    uuid::Uuid::new_v4().to_string()
                } else {
                    instance_id.to_owned()
                };
                let mut descriptor = protocol::Descriptor::new(public_id, kind);
                descriptor.supported_features = declaration.supported_features().to_vec();
                let mut response = serde_json::json!({"ok":true,"descriptor":descriptor});
                // Watch verifies the selected service before requesting a PTY.
                // Its connection still has only the attachment command set.
                if kind == ClientKind::Attachment
                    || declaration
                        .required_features
                        .iter()
                        .any(|f| f == protocol::DESKTOP_FEATURE)
                {
                    response["instance_key"] = app.paths.root_key().into();
                    response["incarnation"] = app.service_boot_id().into();
                }
                write_protocol_response(writer, &response).await?;
                declaration
            }
            Err(error) => {
                let response =
                    serde_json::json!({"ok":false,"error":error.guidance,"protocol_error":error});
                write_protocol_response(writer, &response).await?;
                return Ok(());
            }
        };
        if negotiated.client_kind == ClientKind::SharedReader {
            return application_reads::serve_reader(
                &app,
                connection.admission.clone(),
                &mut reader,
                writer,
                &mut stop,
                &mut release,
                idle_read_deadline,
            )
            .await;
        }
        let desktop = negotiated
            .required_features
            .iter()
            .any(|f| f == protocol::DESKTOP_FEATURE);
        loop {
            let line = tokio::time::timeout(
                idle_read_deadline,
                read_until_shutdown(
                    &mut reader,
                    &mut stop,
                    &mut release,
                    connection.attachment.is_none(),
                    MAX_CONTROL_REQUEST_BYTES,
                    "control request",
                ),
            )
            .await
            .map_err(|_| anyhow!("control connection idle read deadline expired"))??;
            let Some(line) = line else {
                break;
            };
            let mut request_time = if desktop {
                Stage::DesktopFrame
            } else if negotiated.client_kind == ClientKind::Attachment {
                Stage::AttachmentFrame
            } else {
                Stage::CliFrame
            }
            .start();
            debug_assert!(connection.peer_identity.pid > 0);
            let decoded = if desktop {
                tokio::task::spawn_blocking(move || decode_control_request(&line)).await?
            } else {
                decode_control_request(&line)
            };
            let (request, exact_fields, reusable) = match decoded {
                Ok(decoded) => decoded,
                Err(error) => {
                    let failure = ControlResponse::failure(error);
                    request_time.refused(write_control_response(writer, &failure).await)?;
                    break;
                }
            };
            if let Err(error) = connection.admit_request(&negotiated, &request) {
                let failure = ControlResponse::failure(error);
                request_time.refused(write_control_response(writer, &failure).await)?;
                continue;
            }
            let work = ControlWork::for_request(
                &request,
                exact_fields,
                &negotiated,
                connection.attachment.is_some(),
            );
            if request_time.enabled() {
                request_time.stage = frame_stage(&request, negotiated.client_kind, work);
            }
            let processing = Processing::new(&app, work, reusable.then(|| shutdown.subscribe()));
            if let ControlRequest::Desktop {
                instance_key,
                request,
            } = request
            {
                match desktop_frame(
                    &app,
                    &mut connection,
                    &negotiated,
                    instance_key,
                    request,
                    processing,
                )
                .await
                {
                    Ok((frame, ok, None)) => {
                        let write = write_control_frame(writer, &frame).await;
                        request_time.written(write.map(|_| ok))?;
                    }
                    Ok((frame, ok, Some(release))) => {
                        let write = release.write(&app, writer, frame).await;
                        request_time.written(write.map(|sent| sent && ok))?;
                    }
                    Err(error) => {
                        let error = if reusable && error.is::<tokio::task::JoinError>() {
                            crate::permissions::ApprovalOutcomeUnknown.into()
                        } else {
                            error
                        };
                        let failure = ControlResponse::failure(error);
                        request_time.written(write_control_response(writer, &failure).await)?;
                    }
                }
                continue;
            }
            let response = if blocking_control_request(&request) {
                let wait = match request_time.stage {
                    Stage::ServiceStopFrame | Stage::ServiceDrainFrame => Stage::ServicePermit,
                    Stage::AttachmentFrame => Stage::AttachmentPermit,
                    Stage::DesktopFrame => Stage::DesktopPrePermit,
                    Stage::SharedStatusFrame => Stage::SharedStatusPermit,
                    _ => Stage::CliPermit,
                };
                let permit = wait.start().result(processing.acquire(&app).await);
                let permit = permit.map(move |permit| (permit, processing.stop));
                let blocking_app = app.clone();
                let blocking_shutdown = shutdown.clone();
                let blocking_instance = instance.clone();
                let peer_identity = connection.peer_identity.clone();
                let admission = connection.admission.clone();
                match permit {
                    Ok(permit) => match tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        let mut stateless_connection = ConnectionState {
                            admission,
                            peer_identity,
                            attachment: None,
                        };
                        if reusable {
                            stateless_connection
                                .admission
                                .as_mut()
                                .context("Missing peer proof")?
                                .revalidate_after_inventory()?;
                        }
                        dispatch(
                            request,
                            &blocking_app,
                            &blocking_shutdown,
                            &blocking_instance,
                            &mut stateless_connection,
                        )
                        .and_then(|response| encode_control_response(&response))
                    })
                    .await
                    {
                        Ok(Ok((frame, ok))) => {
                            let write = write_control_frame(writer, &frame).await;
                            request_time.written(write.map(|_| ok))?;
                            continue;
                        }
                        Ok(Err(error)) => ControlResponse::failure(error),
                        Err(_) if reusable => ControlResponse::failure(
                            crate::permissions::ApprovalOutcomeUnknown.into(),
                        ),
                        Err(error) => ControlResponse::failure(anyhow!(
                            "control blocking task failed: {error}"
                        )),
                    },
                    Err(error) if error.is::<ControlQueueFull>() => {
                        let failure = ControlResponse::failure(error);
                        request_time.refused(write_control_response(writer, &failure).await)?;
                        continue;
                    }
                    Err(error) => ControlResponse::failure(error),
                }
            } else {
                let shutdown = shutdown.clone();
                let instance = instance.clone();
                let outcome = run_attachment_operation(
                    &app,
                    &mut connection,
                    work,
                    move |app, connection| dispatch(request, app, &shutdown, &instance, connection),
                )
                .await;
                match outcome.and_then(|outcome| outcome) {
                    Ok(response) => response,
                    Err(error) => ControlResponse::failure(error),
                }
            };
            request_time.written(write_control_response(writer, &response).await)?;
        }
        Ok(())
    }
    .await;
    if connection.attachment.is_some() {
        run_attachment_operation(
            &app,
            &mut connection,
            ControlWork::Required,
            |app, connection| connection.release_attachment(app),
        )
        .await?;
    }
    result
}

async fn read_until_shutdown(
    reader: &mut BufReader<OwnedReadHalf>,
    stop: &mut watch::Receiver<bool>,
    release: &mut watch::Receiver<AtomicBool>,
    unattached: bool,
    max_bytes: usize,
    direction: &str,
) -> Result<Option<Vec<u8>>> {
    let mut input = reader.take((max_bytes + 1) as u64);
    let mut line = Vec::new();
    // Input progress restarts only the release grace. The outer deadline covers the whole line.
    loop {
        let bytes = tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => return Ok(None),
            bytes = input.fill_buf() => bytes?,
            _ = claim_idle_release(release), if unattached => return Ok(None),
        };
        if bytes.is_empty() {
            break;
        }
        let newline = bytes.iter().position(|&b| b == b'\n');
        let count = newline.map_or(bytes.len(), |i| i + 1);
        line.extend_from_slice(&bytes[..count]);
        input.consume(count);
        if newline.is_some() {
            break;
        }
    }
    finish_control_message(line, max_bytes, direction)
}

async fn claim_idle_release(release: &mut watch::Receiver<AtomicBool>) {
    let eligible = tokio::time::Instant::now() + IDLE_RELEASE_GRACE;
    if release
        .wait_for(|claim| claim.load(Ordering::Relaxed))
        .await
        .is_ok()
    {
        tokio::time::sleep_until(eligible).await;
        // Claim under the watch read lock so promotion can revoke an unused request.
        if release
            .wait_for(|claim| claim.swap(false, Ordering::Relaxed))
            .await
            .is_ok()
        {
            return;
        }
    }
    std::future::pending().await
}

async fn write_protocol_response(
    writer: &mut OwnedWriteHalf,
    response: &serde_json::Value,
) -> Result<()> {
    let mut frame = serde_json::to_vec(response)?;
    if frame.len() > MAX_CONTROL_REQUEST_BYTES {
        bail!("control protocol response exceeds the 1 MiB message limit")
    }
    frame.push(b'\n');
    tokio::time::timeout(CONTROL_WRITE_DEADLINE, writer.write_all(&frame))
        .await
        .map_err(|_| anyhow!("control response write deadline expired"))??;
    Ok(())
}

fn set_close_on_exec(fd: RawFd) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error())
            .context("read control socket close-on-exec flags");
    }
    if flags & libc::FD_CLOEXEC != 0 {
        return Ok(());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error()).context("set control socket close-on-exec");
    }
    Ok(())
}

fn dispatch(
    request: ControlRequest,
    app: &Application,
    _shutdown: &watch::Sender<bool>,
    instance: &serde_json::Value,
    connection: &mut ConnectionState,
) -> Result<ControlResponse> {
    match request {
        ControlRequest::Desktop { .. } => bail!("Desktop requests require a negotiated connection"),
        ControlRequest::Status => {
            let mut status = app.store.session_status_summary()?;
            status["instance"] = instance.clone();
            status["coordinator"] = app.drain_status()?;
            ControlResponse::success(status)
        }
        ControlRequest::DesktopWorkspace => {
            connection.native_peer(app, Stage::DesktopPreInventory)?;
            let snapshot = crate::workflow::desktop_workspace(
                &app.store,
                &app.paths.root_key(),
                app.service_boot_id(),
            );
            connection.native_peer(app, Stage::DesktopPostInventory)?;
            Ok(ControlResponse {
                ok: true,
                result: snapshot?,
                error: None,
            })
        }
        ControlRequest::AttentionSnapshot => {
            connection.native_peer(app, Stage::DesktopPreInventory)?;
            let snapshot = app.desktop_snapshot();
            connection.native_peer(app, Stage::DesktopPostInventory)?;
            ControlResponse::success(snapshot?)
        }
        ControlRequest::PairCmux => {
            connection.native_peer(app, Stage::DesktopPreInventory)?;
            let proof = crate::supervisor::PairedCmuxProof::capture(
                &connection.peer_identity,
                app.service_boot_id(),
            )?;
            connection.native_peer(app, Stage::DesktopPostInventory)?;
            ControlResponse::success(app.pair_cmux(proof)?)
        }
        ControlRequest::RestartPreview => ControlResponse::success(app.restart_preview()?),
        ControlRequest::DrainWorkspace {
            instance_key,
            boot_id,
            generation,
            revision,
            operation_id,
        } => {
            connection.native_peer(app, Stage::ServiceInventory)?;
            crate::service::shutdown::request_drain(
                app,
                &instance_key,
                &boot_id,
                generation.as_deref(),
                revision,
                operation_id,
            )?;
            ControlResponse::success(serde_json::json!({
                "instance_key": instance_key, "boot_id": boot_id, "draining": true
            }))
        }
        ControlRequest::StopInstalled { binding } => {
            connection.native_peer(app, Stage::ServiceInventory)?;
            let stopped = crate::service::request_bound_drain(app, &binding)?;
            let drain = app.begin_drain().unwrap_or_else(
                |error| serde_json::json!({"draining":true,"pending":format!("{error:#}")}),
            );
            ControlResponse::success(serde_json::json!({"binding":stopped,"drain":drain}))
        }
        ControlRequest::Stop { drain } => {
            crate::service::clear_desired_running(&app.paths)?;
            if drain {
                return ControlResponse::success(app.drain_for_stop()?);
            }
            app.request_idle_shutdown()?;
            ControlResponse::success(
                serde_json::json!({"shutdown_requested": true, "drain": false, "active_dispatch": "quiescent"}),
            )
        }
        ControlRequest::CapabilityLaunch { request } => {
            ControlResponse::success(app.launch_validation(request)?)
        }
        ControlRequest::CapabilityWorkflowLaunch { request } => {
            ControlResponse::success(app.launch_workflow_validation(request)?)
        }
        ControlRequest::CapabilityList => {
            app.supervisor.reconcile()?;
            ControlResponse::success(app.store.list_sessions()?)
        }
        ControlRequest::CapabilityInspect { session_id } => {
            app.supervisor.reconcile()?;
            let mut record = app.store.session_json(&session_id)?;
            record["process_group_members"] =
                serde_json::to_value(app.supervisor.process_group_members(&session_id)?)?;
            let inventory = app.supervisor.role_tool_inventory_status(&session_id)?;
            if let Some(status) = inventory {
                record["role_tool_inventory"] = status.into();
            }
            if record["provider"] == "agy" {
                let epoch = record["transcript_epoch"]
                    .as_str()
                    .context("Missing AGY transcript epoch")?;
                record["agy_startup"] = app
                    .supervisor
                    .inspect_agy_startup(&session_id, epoch, inventory)?
                    .into();
            }
            ControlResponse::success(record)
        }
        ControlRequest::CapabilityTranscript {
            session_id,
            after_epoch,
            after_sequence,
            limit_bytes,
        } => {
            app.store.session_json(&session_id)?;
            ControlResponse::success(transcript::read_frames(
                &app.paths.transcripts,
                &session_id,
                after_epoch.as_deref(),
                after_sequence,
                limit_bytes,
            )?)
        }
        ControlRequest::CapabilityAcquireInput {
            session_id,
            owner_id,
            seconds,
        } => {
            let (lease, expires_at) =
                app.supervisor
                    .acquire_input(&session_id, &owner_id, seconds)?;
            ControlResponse::success(serde_json::json!({"lease": lease, "expires_at": expires_at}))
        }
        ControlRequest::CapabilityRenewInput {
            session_id,
            lease,
            seconds,
        } => {
            let binding = app.supervisor.establish_attachment(&session_id)?;
            let expires_at = app.supervisor.renew_input(&binding, &lease, seconds)?;
            ControlResponse::success(serde_json::json!({"expires_at":expires_at}))
        }
        ControlRequest::CapabilityTakeoverInput {
            session_id,
            owner_id,
            seconds,
        } => {
            let binding = app.supervisor.establish_attachment(&session_id)?;
            let (lease, expires_at) = app
                .supervisor
                .takeover_input(&binding, &owner_id, seconds)?;
            ControlResponse::success(
                serde_json::json!({"lease":lease,"expires_at":expires_at,"takeover":true}),
            )
        }
        ControlRequest::CapabilitySendInput {
            session_id,
            lease,
            data_base64,
        } => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64)?;
            app.supervisor.write_input(&session_id, &lease, &bytes)?;
            ControlResponse::success(serde_json::json!({"written": bytes.len()}))
        }
        ControlRequest::CapabilityReleaseInput { session_id, lease } => {
            let binding = app.supervisor.establish_attachment(&session_id)?;
            app.supervisor.return_operator_input(&binding, &lease)?;
            ControlResponse::success(serde_json::json!({"released": true}))
        }
        ControlRequest::CapabilityResize {
            session_id,
            lease,
            rows,
            cols,
        } => {
            app.supervisor.resize(&session_id, &lease, rows, cols)?;
            ControlResponse::success(
                serde_json::json!({"session_id":session_id,"rows":rows,"cols":cols,"authority":"authenticated_human_control"}),
            )
        }
        ControlRequest::Attach {
            session_id,
            owner_id,
            seconds,
            takeover,
            view_only,
            expected_binding,
            cmux_route_id,
            cmux_surface_route_id,
            cmux_binding_revision,
        } => {
            if connection.attachment.is_some() {
                bail!("this control connection already has an attachment; detach before attaching another session")
            }
            let binding = app.supervisor.establish_attachment(&session_id)?;
            if let Some(expected) = expected_binding.as_ref() {
                expected
                    .validate_route_identifiers()
                    .map_err(|error| anyhow!(error))?;
                if expected.session_id != session_id {
                    bail!("expected attachment session does not match the requested session")
                }
                if expected != &binding {
                    bail!("expected attachment binding no longer matches the live service session")
                }
            }
            if cmux_route_id.is_some() && expected_binding.is_none() {
                bail!("a cmux attachment route requires its exact expected binding")
            }
            if view_only && takeover {
                bail!("a read-only watch attachment cannot take over keyboard control")
            }
            let control_available = {
                let connection = app.store.lock()?;
                crate::store::session_workspace_supported(&connection, &session_id)?
                    && crate::store::terminal_input_supported(&connection, &session_id)?
            };
            if !control_available && (takeover || (cmux_route_id.is_some() && !view_only)) {
                bail!("This session is view only. Attach without requesting keyboard control.")
            }
            if let Some(surface_route_id) = cmux_surface_route_id.as_deref() {
                if cmux_route_id.is_some() {
                    bail!("a persistent cmux surface route cannot be combined with a migration-024 route")
                }
                if !view_only || takeover {
                    bail!("a persistent cmux surface must begin view-only without takeover")
                }
                let binding_revision = cmux_binding_revision
                    .filter(|revision| *revision > 0)
                    .ok_or_else(|| {
                        anyhow!(
                            "a persistent cmux surface route requires a positive binding revision"
                        )
                    })?;
                let expected = expected_binding.as_ref().ok_or_else(|| {
                    anyhow!("a persistent cmux surface route requires its exact expected binding")
                })?;
                let surface = app.store.cmux_session_surface(surface_route_id)?;
                if surface.service_boot_id != app.service_boot_id()
                    || surface.binding != binding
                    || expected != &binding
                    || surface.binding_revision != binding_revision
                {
                    bail!("persistent cmux surface route does not match this exact current binding and revision")
                }
                let surface = app.store.mark_cmux_session_surface_connected(
                    surface_route_id,
                    app.service_boot_id(),
                    &binding,
                    binding_revision,
                )?;
                connection.attachment = Some(ConnectionAttachment {
                    output: AttachmentOutput::default(),
                    binding: binding.clone(),
                    owner_id,
                    lease: None,
                    cmux_route_id: None,
                    cmux_surface_route_id: Some(surface_route_id.to_owned()),
                    cmux_binding_revision: Some(binding_revision),
                });
                return ControlResponse::success(serde_json::json!({
                    "mode":"view_only",
                    "actual_input_state":"view_only",
                    "desired_input_state":surface.desired_input_state,
                    "binding_revision":surface.binding_revision,
                    "control_revision":surface.control_revision,
                    "control_available":control_available,
                }));
            }
            if cmux_binding_revision.is_some() {
                bail!("a cmux binding revision requires the persistent cmux surface protocol")
            }
            let requested_mode = if view_only {
                CmuxAttachmentMode::Watch
            } else {
                CmuxAttachmentMode::Control
            };
            if let Some(route_id) = cmux_route_id.as_deref() {
                let route = app.store.cmux_attachment_route(route_id)?;
                if route.binding != binding || route.mode != requested_mode {
                    bail!("cmux attachment route does not match this exact binding and requested mode")
                }
            }
            let active_owner = app.store.active_input_lease_owner(&session_id)?;
            let claimed_route_id = if let Some(route_id) = cmux_route_id.as_deref() {
                // This atomic transition checks the service boot, exact binding,
                // mode, pending state, and live surface before any input authority
                // can be acquired or revoked. A copied or already-live route fails
                // here without disturbing its current input owner.
                app.store.mark_cmux_attachment_connected(
                    route_id,
                    app.service_boot_id(),
                    &binding,
                    requested_mode,
                )?;
                Some(route_id)
            } else {
                None
            };
            let ownership = if view_only || !control_available {
                connection.attachment = Some(ConnectionAttachment {
                    output: AttachmentOutput::default(),
                    binding: binding.clone(),
                    owner_id: owner_id.clone(),
                    lease: None,
                    cmux_route_id: cmux_route_id.clone(),
                    cmux_surface_route_id: None,
                    cmux_binding_revision: None,
                });
                serde_json::json!({"mode":"watch","control_available":control_available})
            } else if takeover && active_owner.is_some() {
                let (lease, expires_at) =
                    match app.supervisor.takeover_input(&binding, &owner_id, seconds) {
                        Ok(lease) => lease,
                        Err(error) => {
                            if let Some(route_id) = claimed_route_id {
                                release_claimed_cmux_route(app, route_id, &binding);
                            }
                            return Err(error);
                        }
                    };
                connection.attachment = Some(ConnectionAttachment {
                    output: AttachmentOutput::default(),
                    binding: binding.clone(),
                    owner_id: owner_id.clone(),
                    lease: Some(lease),
                    cmux_route_id: cmux_route_id.clone(),
                    cmux_surface_route_id: None,
                    cmux_binding_revision: None,
                });
                serde_json::json!({"mode":"owner","expires_at":expires_at,"takeover":true})
            } else {
                match app
                    .supervisor
                    .acquire_input(&session_id, &owner_id, seconds)
                {
                    Ok((lease, expires_at)) => {
                        connection.attachment = Some(ConnectionAttachment {
                            output: AttachmentOutput::default(),
                            binding: binding.clone(),
                            owner_id: owner_id.clone(),
                            lease: Some(lease),
                            cmux_route_id: cmux_route_id.clone(),
                            cmux_surface_route_id: None,
                            cmux_binding_revision: None,
                        });
                        serde_json::json!({"mode":"owner","expires_at":expires_at,"takeover":false})
                    }
                    Err(error) => match app.store.active_input_lease_owner(&session_id) {
                        Ok(Some((active_owner, active_expires_at))) => {
                            connection.attachment = Some(ConnectionAttachment {
                                output: AttachmentOutput::default(),
                                binding: binding.clone(),
                                owner_id: owner_id.clone(),
                                lease: None,
                                cmux_route_id: cmux_route_id.clone(),
                                cmux_surface_route_id: None,
                                cmux_binding_revision: None,
                            });
                            serde_json::json!({"mode":"view_only","reason":"another authenticated terminal has keyboard control","active_owner_id":active_owner,"active_expires_at":active_expires_at,"takeover_available":true,"acquire_error":format!("{error:#}")})
                        }
                        Ok(None) => {
                            if let Some(route_id) = claimed_route_id {
                                release_claimed_cmux_route(app, route_id, &binding);
                            }
                            return Err(error);
                        }
                        Err(owner_error) => {
                            if let Some(route_id) = claimed_route_id {
                                release_claimed_cmux_route(app, route_id, &binding);
                            }
                            return Err(owner_error);
                        }
                    },
                }
            };
            ControlResponse::success(ownership)
        }
        ControlRequest::CmuxAttachmentFailed { route_id, binding } => {
            app.store
                .mark_cmux_attachment_failed(&route_id, app.service_boot_id(), &binding)?;
            ControlResponse::success(serde_json::json!({"recorded":true}))
        }
        ControlRequest::CmuxSessionSurfaceFailed {
            surface_route_id,
            binding,
            binding_revision,
        } => {
            app.store.mark_cmux_session_surface_failed(
                &surface_route_id,
                app.service_boot_id(),
                &binding,
                binding_revision,
            )?;
            ControlResponse::success(
                serde_json::json!({"recorded":true,"protocol":"persistent_cmux"}),
            )
        }
        ControlRequest::AttachmentTranscript {
            after_epoch,
            after_sequence,
            limit_bytes,
        } => connection
            .attachment
            .as_mut()
            .context("Attach to a session before reading terminal output")?
            .poll(
                app,
                after_epoch.as_deref(),
                after_sequence,
                limit_bytes.min(512 * 1024),
            ),
        ControlRequest::AttachmentControlSync => {
            let (binding, owner_id, surface_route_id, binding_revision) =
                persistent_attachment_parts(connection)?;
            // Opening can finish between a Hold reply and the next sync. A
            // notice polled in that interval belongs to the pre-sync view.
            let prior = connection.attachment.as_mut().and_then(|attachment| {
                let output = &mut attachment.output;
                let synced = output.synced_revision.take();
                output.permit.take().filter(|p| p.revision == synced)
            });
            let directive = app.store.cmux_attachment_control_directive(
                &surface_route_id,
                app.service_boot_id(),
                &binding,
                binding_revision,
            )?;
            match directive.disposition {
                CmuxAttachmentControlDisposition::Retire => {
                    clear_connection_lease(app, connection);
                    let surface = current_persistent_surface(app, &surface_route_id)?;
                    return ControlResponse::success(persistent_sync_payload(
                        &surface,
                        "This cmux attachment is retired. It released any in-memory lease and will not focus, respawn, inject into, or close its historical terminal. The client must now detach so this exact binding records ended before any replacement can be reserved.",
                    ));
                }
                CmuxAttachmentControlDisposition::Hold => {
                    let surface = current_persistent_surface(app, &surface_route_id)?;
                    return ControlResponse::success(persistent_sync_payload(
                        &surface,
                        "cmux presentation is uncertain. This sync preserved the existing lease and control revision; it will not acquire, release, renew, resize, or take over input until the exact presentation state is resolved.",
                    ));
                }
                CmuxAttachmentControlDisposition::Apply => {}
            }
            let control = crate::store::CmuxControl {
                surface: &surface_route_id,
                boot: app.service_boot_id(),
                owner: &owner_id,
                binding: &binding,
                revision: binding_revision,
                directive: &directive,
            };
            let current_binding = app.supervisor.establish_attachment(&binding.session_id);
            let outcome = if current_binding.as_ref().ok() == Some(&binding) {
                apply_persistent_input(app, connection, control)
            } else {
                control.retire(&app.store).map(|()| {
                    clear_connection_lease(app, connection);
                    "The exact provider binding is no longer current. This historical terminal will not be reused; the connection released any in-memory lease."
                })
            };
            let surface = current_persistent_surface(app, &surface_route_id)?;
            if matches!(surface.surface_state.as_str(), "unknown" | "opening")
                && surface.attachment_state == "live"
            {
                return ControlResponse::success(persistent_sync_payload(
                    &surface,
                    "cmux presentation is uncertain. Input is on hold.",
                ));
            }
            let message = outcome?;
            if let Some(attachment) = &mut connection.attachment {
                attachment.output.synced_revision = Some(surface.control_revision);
                attachment.output.permit = prior.filter(|p| {
                    surface.surface_state == "open"
                        && surface.attachment_state == "live"
                        && surface.applied_revision == surface.control_revision
                        && p.revision == Some(surface.control_revision)
                        && p.lease_hash == attachment.lease.as_deref().map(crate::auth::hash_secret)
                });
            }
            ControlResponse::success(persistent_sync_payload(&surface, message))
        }
        ControlRequest::AttachmentRenew { seconds } => {
            let result = with_attachment_input(app, connection, |binding, lease, control, _| {
                app.supervisor
                    .renew_bound_input(binding, lease, seconds, control)
            });
            if result.is_err() {
                if let Some(attachment) = connection.attachment.as_mut() {
                    attachment.output.permit = None;
                    if attachment.cmux_surface_route_id.is_none() {
                        attachment.lease = None;
                    }
                }
            }
            let expires_at = result?;
            ControlResponse::success(serde_json::json!({"mode":"owner","expires_at":expires_at}))
        }
        ControlRequest::AttachmentSendInput {
            data_base64,
            withheld_notice_ack,
        } => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64)?;
            let outcome =
                with_attachment_input(app, connection, |binding, lease, control, output| {
                    let evidence =
                        output.evidence(binding, lease, control, withheld_notice_ack.as_deref());
                    app.supervisor.write_bound_input(
                        binding,
                        lease,
                        &bytes,
                        None,
                        control,
                        Some(evidence),
                    )
                })?;
            match outcome {
                crate::supervisor::InputOutcome::Held => {
                    if let Some(permit) = connection
                        .attachment
                        .as_mut()
                        .and_then(|a| a.output.permit.as_mut())
                    {
                        permit.armed = false;
                    }
                    Ok(ControlResponse {
                        ok: false,
                        result: serde_json::json!({"written": 0}),
                        error: Some(InputHeld.to_string()),
                    })
                }
                crate::supervisor::InputOutcome::Written => {
                    ControlResponse::success(serde_json::json!({"written":bytes.len()}))
                }
            }
        }
        ControlRequest::AttachmentResize { rows, cols } => {
            if let Some(attachment) = &mut connection.attachment {
                attachment.output.permit = None;
            }
            with_attachment_input(app, connection, |binding, lease, control, _| {
                app.supervisor
                    .resize_bound_attachment(binding, lease, rows, cols, control)
            })?;
            ControlResponse::success(
                serde_json::json!({"rows":rows,"cols":cols,"authority":"authenticated_human_control"}),
            )
        }
        ControlRequest::AttachmentDetach { return_keyboard } => {
            if return_keyboard {
                if connection.attachment()?.cmux_surface_route_id.is_some() {
                    let (binding, owner, surface, revision) =
                        persistent_attachment_parts(connection)?;
                    let boot = app.service_boot_id();
                    let directive = app
                        .store
                        .cmux_attachment_control_directive(&surface, boot, &binding, revision)?;
                    return_persistent_input(
                        app,
                        connection,
                        crate::store::CmuxControl {
                            surface: &surface,
                            boot,
                            owner: &owner,
                            binding: &binding,
                            revision,
                            directive: &directive,
                        },
                    )?;
                } else {
                    let (binding, lease) = connection.lease()?;
                    app.supervisor.return_operator_input(binding, lease)?;
                }
                if let Some(attachment) = connection.attachment.as_mut() {
                    attachment.lease = None;
                }
            }
            connection.release_attachment(app);
            ControlResponse::success(serde_json::json!({"detached":true,"provider_stopped":false}))
        }
        ControlRequest::CapabilityInterrupt { session_id } => {
            app.supervisor.interrupt(&session_id)?;
            ControlResponse::success(
                serde_json::json!({"interrupt_requested": true, "quiescent": false}),
            )
        }
        ControlRequest::CapabilityResume { session_id, prompt } => {
            ControlResponse::success(app.resume_validation(&session_id, &prompt)?)
        }
        ControlRequest::CapabilityRecordProof { proof } => {
            ControlResponse::success(app.store.record_capability_proof(&proof)?)
        }
        ControlRequest::CapabilityRecordFunctionalProof { proof } => {
            ControlResponse::success(app.record_functional_main_checkout_proof(&proof)?)
        }
        ControlRequest::HumanCommand { command } => {
            if matches!(
                command,
                crate::domain::HumanCommand::ApproveWorkspaceSetup { .. }
                    | crate::domain::HumanCommand::ResumeReviewCommit { .. }
                    | crate::domain::HumanCommand::CleanupWorkspace { .. }
                    | crate::domain::HumanCommand::SetCapacity { .. }
                    | crate::domain::HumanCommand::SetProviderCapacity { .. }
                    | crate::domain::HumanCommand::SetStartingBranch { .. }
                    | crate::domain::HumanCommand::SetDeliveryRepository { .. }
            ) {
                anyhow::bail!("Review workspace setup in the desktop app.")
            }
            ControlResponse::success(app.execute_human_command(&command)?)
        }
        ControlRequest::SchedulerRunOnce => ControlResponse::success(app.coordinator_tick()?),
        ControlRequest::SnapshotFreeze {
            attempt_id,
            snapshot_kind,
        } => {
            app.supervisor.reconcile()?;
            ControlResponse::success(app.reviews.freeze(&attempt_id, &snapshot_kind)?)
        }
        ControlRequest::SnapshotVerify { snapshot_id } => {
            ControlResponse::success(serde_json::json!({
                "snapshot_id": snapshot_id,
                "verified": app.reviews.verify(&snapshot_id)?,
            }))
        }
        ControlRequest::RoleDispatch {
            attempt_id,
            role,
            lane,
            prompt,
        } => ControlResponse::success(match lane {
            Some(lane) => {
                if role != RoleKind::Implementer {
                    bail!("only implementer dispatch accepts a lane")
                }
                app.dispatch_implementation_lane(&attempt_id, &lane, &prompt)?
            }
            None => app.dispatch_attempt_role(&attempt_id, role, &prompt)?,
        }),
        ControlRequest::TripSetupDispatch { attempt_id, role } => {
            ControlResponse::success(app.dispatch_trip_setup_role(&attempt_id, role)?)
        }
        ControlRequest::RoleSwitchFinish { intent_id } => {
            ControlResponse::success(app.roles.finish_switch(&intent_id)?)
        }
        ControlRequest::RoleResume { session_id, prompt } => {
            ControlResponse::success(app.resume_role_session(&session_id, &prompt)?)
        }
        ControlRequest::RestartResume {
            operation_id,
            session_ids,
        } => ControlResponse::success(
            app.resume_restart_sessions(&operation_id, session_ids.as_deref())?,
        ),
        ControlRequest::RoleSwitchRequest {
            operation_id,
            attempt_id,
            role,
            old_generation_id,
            settings_revision,
            snapshot_id,
            handoff,
            expected_task_version,
        } => ControlResponse::success(serde_json::json!({"intent_id":app.roles.request_switch(
                &operation_id,&attempt_id,&role,&old_generation_id,settings_revision,&snapshot_id,handoff,expected_task_version
            )?,"state":"stopping_old"})),
        ControlRequest::GuidanceDeliver { guidance_id } => {
            ControlResponse::success(app.roles.deliver_guidance(&guidance_id)?)
        }
        ControlRequest::State => ControlResponse::success(crate::workflow::state(&app.store)?),
        ControlRequest::TaskRecoveryBindings { task_id } => ControlResponse::success(
            crate::workflow::task_recovery_bindings(&app.store, &task_id)?,
        ),
        ControlRequest::Diagnostics { limit } => {
            ControlResponse::success(app.diagnostics.read_sanitized(limit.min(2_000))?)
        }
        ControlRequest::CheckRun {
            attempt_id,
            suite_name,
            check_id,
        } => ControlResponse::success(match (check_id, suite_name) {
            (Some(check), None) => app.checks.run_selected(&attempt_id, &check)?,
            (None, Some(suite)) => app.checks.run_configured(&attempt_id, &suite)?,
            _ => bail!("check run requires exactly one selected check_id or legacy suite_name"),
        }),
        ControlRequest::LegacyPreview { source } => {
            ControlResponse::success(serde_json::to_value(crate::import::preview(&source)?)?)
        }
        ControlRequest::LegacyImport {
            operation_id,
            project_id,
            expected_project_version,
            source,
            expected_source_hash,
        } => ControlResponse::success(crate::import::apply(
            &app.store,
            &operation_id,
            &project_id,
            expected_project_version,
            &source,
            &expected_source_hash,
        )?),
        ControlRequest::HistoryExport { view_id } => {
            ControlResponse::success(crate::cmux::history_export_for_view(app, &view_id)?)
        }
        ControlRequest::ProviderValidationPreview { request } => {
            ControlResponse::success(app.preview_provider_validation(&request)?)
        }
        ControlRequest::ProviderValidationStart { request } => {
            ControlResponse::success(app.start_provider_validation(&request)?)
        }
        ControlRequest::ProviderValidationReconcile { request } => {
            ControlResponse::success(app.reconcile_provider_validation_start(&request)?)
        }
        ControlRequest::ProviderValidationInspect { batch_id } => {
            ControlResponse::success(app.inspect_provider_validation(&batch_id)?)
        }
        ControlRequest::ProviderValidationCancel { batch_id } => {
            ControlResponse::success(app.cancel_provider_validation(&batch_id)?)
        }
        ControlRequest::ChatPlanStatus { query } => {
            connection.native_peer(app, Stage::DesktopPreInventory)?;
            let status = crate::workflow::chat_plans::read(app, &query)?;
            connection.native_peer(app, Stage::DesktopPostInventory)?;
            ControlResponse::success(status)
        }
        ControlRequest::WorkflowCommand { command } => {
            let plan = command.chat_plan_thread().is_some();
            if plan {
                connection.native_peer(app, Stage::DesktopPreInventory)?;
            }
            let outcome = app.execute_workflow_command(&command)?;
            if plan {
                connection.native_peer(app, Stage::DesktopPostInventory)?;
            }
            ControlResponse::success(outcome)
        }
    }
}

fn control_request_allowed(kind: ClientKind, request: &ControlRequest) -> bool {
    match kind {
        ClientKind::Browser | ClientKind::HumanCli => true,
        ClientKind::SharedReader => false,
        ClientKind::Attachment => matches!(
            request,
            ControlRequest::Attach { .. }
                | ControlRequest::AttachmentTranscript { .. }
                | ControlRequest::AttachmentRenew { .. }
                | ControlRequest::AttachmentControlSync
                | ControlRequest::AttachmentSendInput { .. }
                | ControlRequest::AttachmentResize { .. }
                | ControlRequest::AttachmentDetach { .. }
                | ControlRequest::CmuxAttachmentFailed { .. }
                | ControlRequest::CmuxSessionSurfaceFailed { .. }
        ),
    }
}

fn blocking_control_request(request: &ControlRequest) -> bool {
    match request {
        ControlRequest::Attach { .. }
        | ControlRequest::AttachmentTranscript { .. }
        | ControlRequest::AttachmentRenew { .. }
        | ControlRequest::AttachmentControlSync
        | ControlRequest::AttachmentSendInput { .. }
        | ControlRequest::AttachmentResize { .. }
        | ControlRequest::AttachmentDetach { .. } => false,
        ControlRequest::Status
        | ControlRequest::Desktop { .. }
        | ControlRequest::AttentionSnapshot
        | ControlRequest::DesktopWorkspace
        | ControlRequest::PairCmux
        | ControlRequest::RestartPreview
        | ControlRequest::Stop { .. }
        | ControlRequest::StopInstalled { .. }
        | ControlRequest::DrainWorkspace { .. }
        | ControlRequest::CapabilityLaunch { .. }
        | ControlRequest::CapabilityWorkflowLaunch { .. }
        | ControlRequest::CapabilityList
        | ControlRequest::CapabilityInspect { .. }
        | ControlRequest::CapabilityTranscript { .. }
        | ControlRequest::CapabilityAcquireInput { .. }
        | ControlRequest::CapabilityRenewInput { .. }
        | ControlRequest::CapabilityTakeoverInput { .. }
        | ControlRequest::CapabilitySendInput { .. }
        | ControlRequest::CapabilityReleaseInput { .. }
        | ControlRequest::CapabilityResize { .. }
        | ControlRequest::CmuxAttachmentFailed { .. }
        | ControlRequest::CmuxSessionSurfaceFailed { .. }
        | ControlRequest::CapabilityInterrupt { .. }
        | ControlRequest::CapabilityResume { .. }
        | ControlRequest::CapabilityRecordProof { .. }
        | ControlRequest::CapabilityRecordFunctionalProof { .. }
        | ControlRequest::HumanCommand { .. }
        | ControlRequest::SchedulerRunOnce
        | ControlRequest::SnapshotFreeze { .. }
        | ControlRequest::SnapshotVerify { .. }
        | ControlRequest::RoleDispatch { .. }
        | ControlRequest::TripSetupDispatch { .. }
        | ControlRequest::RoleSwitchFinish { .. }
        | ControlRequest::RoleResume { .. }
        | ControlRequest::RestartResume { .. }
        | ControlRequest::RoleSwitchRequest { .. }
        | ControlRequest::GuidanceDeliver { .. }
        | ControlRequest::State
        | ControlRequest::TaskRecoveryBindings { .. }
        | ControlRequest::Diagnostics { .. }
        | ControlRequest::CheckRun { .. }
        | ControlRequest::LegacyPreview { .. }
        | ControlRequest::LegacyImport { .. }
        | ControlRequest::HistoryExport { .. }
        | ControlRequest::ProviderValidationPreview { .. }
        | ControlRequest::ProviderValidationStart { .. }
        | ControlRequest::ProviderValidationReconcile { .. }
        | ControlRequest::ProviderValidationInspect { .. }
        | ControlRequest::ProviderValidationCancel { .. }
        | ControlRequest::WorkflowCommand { .. }
        | ControlRequest::ChatPlanStatus { .. } => true,
    }
}

pub(crate) fn signal_shutdown(shutdown: &watch::Sender<bool>) -> Result<()> {
    match shutdown.send(true) {
        Ok(()) => Ok(()),
        Err(_) if *shutdown.borrow() => Ok(()),
        Err(_) => Err(anyhow!("service shutdown channel is closed")),
    }
}

async fn read_control_message<R>(
    reader: &mut R,
    max_bytes: usize,
    direction: &str,
) -> Result<Option<Vec<u8>>>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    reader
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut line)
        .await?;
    finish_control_message(line, max_bytes, direction)
}

fn finish_control_message(
    mut line: Vec<u8>,
    max_bytes: usize,
    direction: &str,
) -> Result<Option<Vec<u8>>> {
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        if line.len() > max_bytes {
            bail!("{direction} exceeds the {max_bytes} byte message limit")
        }
        bail!("{direction} must be newline-delimited")
    }
    line.pop();
    Ok(Some(line))
}

fn encode_control_response(response: &ControlResponse) -> Result<(Vec<u8>, bool)> {
    let mut encoded = serde_json::to_vec(response)?;
    let oversized = encoded.len() > MAX_CONTROL_RESPONSE_BYTES;
    if oversized {
        encoded = serde_json::to_vec(&ControlResponse::failure(anyhow!(
            "control response exceeds the 16 MiB message limit"
        )))?;
    }
    encoded.push(b'\n');
    Ok((encoded, response.ok && !oversized))
}

async fn write_control_response(
    writer: &mut OwnedWriteHalf,
    response: &ControlResponse,
) -> Result<bool> {
    let (frame, ok) = encode_control_response(response)?;
    write_control_frame(writer, &frame).await?;
    Ok(ok)
}

async fn write_control_frame(writer: &mut OwnedWriteHalf, frame: &[u8]) -> Result<()> {
    tokio::time::timeout(CONTROL_WRITE_DEADLINE, writer.write_all(frame))
        .await
        .map_err(|_| anyhow!("control response write deadline expired"))??;
    Ok(())
}

pub async fn request(socket: &Path, request: &ControlRequest) -> Result<ControlResponse> {
    let connection = ControlConnection::connect(socket).await;
    if matches!(request, ControlRequest::Stop { .. }) {
        return connection
            .context("This attempt did not send Stop. Check the service status.")?
            .request(request)
            .await
            .context("Stop is unconfirmed. Check the service status before retrying.");
    }
    connection?.request(request).await
}

// Service status folds negotiation failures into offline_or_unavailable.
pub(crate) async fn check_desktop_offline(socket: &Path) -> Result<()> {
    use std::io::{Error, ErrorKind};

    match ControlConnection::connect(socket).await {
        Ok(_) => bail!(
            "The service responded but its status could not be verified. Refresh before retrying."
        ),
        Err(error) => match error.downcast_ref::<Error>().map(Error::kind) {
            Some(ErrorKind::NotFound | ErrorKind::ConnectionRefused) => Ok(()),
            _ => Err(error),
        },
    }
}

fn remove_stale_socket(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => std::fs::remove_file(path)
            .with_context(|| format!("remove stale socket {}", path.display())),
        Ok(_) => bail!("refusing to replace non-socket path {}", path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("inspect stale socket {}", path.display()))
        }
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct AuditToken {
    values: [u32; 8],
}

#[derive(Clone)]
struct PeerAdmissionProof {
    identity: PeerProcessIdentity,
    #[cfg(target_os = "macos")]
    audit_token: AuditToken,
}

#[cfg(target_os = "macos")]
impl PeerAdmissionProof {
    fn revalidate_after_inventory(&mut self) -> Result<()> {
        self.audit_token.validate_live()
    }

    fn executable_path(&self) -> Result<std::path::PathBuf> {
        self.audit_token.executable_path()
    }
}

#[cfg(not(target_os = "macos"))]
impl PeerAdmissionProof {
    fn executable_path(&self) -> Result<std::path::PathBuf> {
        bail!("verifying the control client requires the supported macOS audit-token connector")
    }

    fn revalidate_after_inventory(&mut self) -> Result<()> {
        bail!("verifying the control client requires the supported macOS audit-token connector")
    }
}

#[cfg(target_os = "macos")]
#[link(name = "bsm")]
extern "C" {
    fn audit_token_to_pid(token: AuditToken) -> libc::pid_t;
    fn audit_token_to_pidversion(token: AuditToken) -> libc::c_int;
    fn audit_token_to_euid(token: AuditToken) -> libc::uid_t;
}

#[cfg(target_os = "macos")]
#[link(name = "proc")]
extern "C" {
    fn proc_pidpath_audittoken(
        token: *mut AuditToken,
        buffer: *mut libc::c_void,
        buffer_size: u32,
    ) -> libc::c_int;
}

#[cfg(target_os = "macos")]
impl AuditToken {
    pub(crate) fn from_stream(stream: &UnixStream) -> Result<Self> {
        let mut token = Self { values: [0; 8] };
        let mut length = std::mem::size_of::<Self>() as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERTOKEN,
                (&mut token as *mut Self).cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error()).context("read peer audit token");
        }
        if length as usize != std::mem::size_of::<Self>() {
            bail!("peer audit token has an unexpected size")
        }
        Ok(token)
    }

    pub(crate) fn same_user_pid(self) -> Result<u32> {
        let pid = unsafe { audit_token_to_pid(self) };
        let version = unsafe { audit_token_to_pidversion(self) };
        if unsafe { audit_token_to_euid(self) } != unsafe { libc::geteuid() } {
            bail!("socket requires a kernel-authenticated same-user peer")
        }
        if pid <= 0 || version <= 0 {
            bail!("peer audit token has no usable PID/version identity")
        }
        Ok(pid as u32)
    }

    pub(crate) fn validate_live(self) -> Result<()> {
        self.executable_path().map(|_| ())
    }

    /// The kernel resolves the token's exact process generation, never a reused PID.
    fn executable_path(mut self) -> Result<std::path::PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let mut path = [0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let length = unsafe {
            proc_pidpath_audittoken(&mut self, path.as_mut_ptr().cast(), path.len() as u32)
        };
        if length <= 0 {
            return Err(std::io::Error::last_os_error())
                .context("kernel validation of peer audit token");
        }
        let path = path
            .get(..length as usize)
            .context("peer executable path has an unexpected size")?;
        Ok(std::ffi::OsStr::from_bytes(path).into())
    }
}

#[cfg(target_os = "macos")]
fn peer_admission(stream: &UnixStream) -> Result<PeerAdmissionProof> {
    let audit_token = AuditToken::from_stream(stream)?;
    let pid = audit_token.same_user_pid()?;
    audit_token.validate_live()?;
    let native_start_marker = crate::supervisor::native_start_marker(pid)?;
    audit_token.validate_live()?;
    let identity =
        PeerProcessIdentity::new(pid, native_start_marker).map_err(anyhow::Error::msg)?;
    Ok(PeerAdmissionProof {
        identity,
        audit_token,
    })
}

#[cfg(not(target_os = "macos"))]
fn peer_admission(_stream: &UnixStream) -> Result<PeerAdmissionProof> {
    bail!("verifying the control client requires the supported macOS audit-token connector")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InstancePaths;
    use crate::domain::{
        AttachmentBinding, CmuxAttachmentMode, CmuxKeyboardControlAction, ProcessIdentity,
    };
    use crate::store::Store;
    use rusqlite::params;
    use std::cell::Cell;
    use std::os::fd::AsRawFd;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    #[test]
    fn functional_main_proof_transport_keeps_the_contract_explicit() {
        let proof = serde_json::json!({"qualification_contract":"functional-v2","operation_id":"publish",
            "session_id":"session","evidence_reference":"native-reference","main":{
                "observation_request_hash":"request","native_command":"/bin/cat -- '/owned/challenge'",
                "native_session_id":"native","role_generation_id":"generation",
                "observation":{"status":"passed","binding_hash":"binding","challenge":"nonce","session_mode":"retained"}}});
        let request =
            serde_json::json!({"kind":"capability_record_functional_proof","proof":proof});
        let parsed: ControlRequest = serde_json::from_value(request.clone()).unwrap();
        assert!(blocking_control_request(&parsed));
        assert_eq!(serde_json::to_value(parsed).unwrap(), request);
        let mut wrong = request.clone();
        wrong["kind"] = "capability_record_proof".into();
        assert!(serde_json::from_value::<ControlRequest>(wrong).is_err());
        let mut unknown = request;
        unknown["proof"]["qualification_contract"] = "functional-v3".into();
        assert!(serde_json::from_value::<ControlRequest>(unknown).is_err());
        let mut legacy = serde_json::json!({"kind":"capability_record_proof","proof":{
            "operation_id":"legacy","session_id":"session","evidence_reference":"native-reference",
            "direct_write_denied":true,"compound_denied":true,"redirect_denied":true,
            "sentinel_relative_path":"sentinel","native_resume_session_id":"native","history_nonce":"nonce"}});
        assert!(serde_json::from_value::<ControlRequest>(legacy.clone()).is_ok());
        legacy["proof"]["qualification_contract"] = "functional-v2".into();
        assert!(serde_json::from_value::<ControlRequest>(legacy).is_err());
    }

    fn control_test_application() -> (std::path::PathBuf, Application, AttachmentBinding) {
        let root =
            std::env::temp_dir().join(format!("agentpane-control-g14-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let binding = AttachmentBinding {
            session_id: uuid::Uuid::new_v4().to_string(),
            role_generation_id: uuid::Uuid::new_v4().to_string(),
            transcript_epoch: uuid::Uuid::new_v4().to_string(),
            process: ProcessIdentity {
                pid: 8181,
                process_group_id: 8181,
                native_start_marker: "control-g14-live-process".into(),
                observed_started_at: "2026-01-01T00:00:00Z".into(),
            },
        };
        let connection = store.lock().unwrap();
        connection.execute_batch(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('project','project','/tmp/project','control-g14-project','base','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('task','project','task','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('attempt','task','context','planning','base',1,'running','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
             INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                                    policy_json,state,created_at,updated_at)
               VALUES('workspace','attempt','control-g14-project','/tmp/agentpane-worktrees/attempt','base','base',
                      json_object('workspace_mode','isolated_worktree','workspace_ownership','owned_worktree'),
                      'ready','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');",
        ).unwrap();
        connection.execute(
            "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
             VALUES(?1,'attempt','manager','codex',1,1,'running','control-g14-authority','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            params![binding.role_generation_id],
        ).unwrap();
        connection.execute(
            "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,
                                  process_identity_json,transcript_epoch,created_at,updated_at)
             VALUES(?1,?2,'codex','running',json_object('cwd',(SELECT path FROM workspaces WHERE attempt_id='attempt')),'fixture',?3,?4,
                    '2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')",
            params![
                binding.session_id,
                binding.role_generation_id,
                serde_json::to_string(&binding.process).unwrap(),
                binding.transcript_epoch,
            ],
        ).unwrap();
        drop(connection);
        let app = Application::new(paths, store, std::env::current_exe().unwrap()).unwrap();
        (root, app, binding)
    }

    #[test]
    fn desktop_workspace_links_display_fields_without_notification_or_launch_data() -> Result<()> {
        use serde_json::json;

        let (root, app, binding) = control_test_application();
        let preview = format!("{}🦀", "a".repeat(8191));
        {
            let connection = app.store.lock()?;
            connection.execute(
                "UPDATE tasks SET description=?1 WHERE id='task'",
                params![format!("{preview}private-tail")],
            )?;
            connection.execute_batch(
                r#"UPDATE attempts SET phase='awaiting_plan_approval',plan_hash='private-plan';
                   UPDATE sessions SET readiness_state='ready',native_session_id='private-thread',
                     launch_config_json='{"prompt":"private-prompt","token":"private-token"}';"#,
            )?;
        }
        let key = app.paths.root_key();
        let workspace =
            crate::workflow::desktop_workspace(&app.store, &key, app.service_boot_id())?;
        let notification = serde_json::to_value(app.desktop_snapshot()?)?;
        assert_eq!(notification["state"], "complete");
        assert_eq!(workspace["revision"], notification["revision"]);
        assert_eq!(workspace["instance_key"], key);
        assert_eq!(workspace["incarnation"], app.service_boot_id());
        assert_eq!(
            workspace["projects"],
            json!([{"id":"project","name":"project","path":"/tmp/project","paused":true}])
        );
        let tasks = workspace["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task["id"], "task");
        assert_eq!(task["project_id"], "project");
        assert_eq!(task["lifecycle"], "in_progress");
        assert_eq!(task["phase"], "awaiting_plan_approval");
        assert_eq!(task["description"], preview);
        assert_eq!(task["truncated"], true);
        assert!(task["waiting"].is_string());
        assert_eq!(task["next"], "Review plan");
        let attention = workspace["attention"].as_array().unwrap();
        assert!(attention.iter().any(|item| {
            item["task_id"] == "task"
                && item["title"] == "Plan ready for your approval"
                && item["reason"].is_string()
                && item["action"] == "Review plan"
        }));
        assert!(attention
            .iter()
            .any(|item| item["task_id"].is_null() && item["action"] == "Open project settings"));
        let entries = notification["entries"].as_array().unwrap();
        assert!(entries.iter().any(|entry| {
            entry["attention_id"] == "attempt:attempt:awaiting_plan_approval"
                && entry["episode_key"].is_string()
                && entry["target"]["plan_hash"] == "private-plan"
        }));
        assert_eq!(
            workspace["sessions"],
            json!([{"id":binding.session_id,"task_id":"task","role":"manager",
                    "provider":"codex","readiness":"ready"}])
        );
        let encoded = serde_json::to_string(&workspace)?;
        assert!(!encoded.contains("private-"));
        assert!(!encoded.contains("episode"));
        assert!(!encoded.contains(&binding.transcript_epoch));
        assert!(!encoded.contains(&binding.role_generation_id));

        app.store.lock()?.execute(
            "UPDATE tasks SET archived_at=created_at,lifecycle='done' WHERE id='task'",
            [],
        )?;
        let archived = crate::workflow::desktop_workspace(&app.store, &key, app.service_boot_id())?;
        assert_eq!(archived["tasks"], json!([]));
        assert_eq!(archived["sessions"][0]["id"], binding.session_id);
        assert_eq!(archived["sessions"][0].get("task_id"), Some(&json!(null)));
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_explains_blocked_and_eligible_drafts() -> Result<()> {
        use crate::trip;

        let (root, app, _) = control_test_application();
        app.store.lock()?.execute(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
             VALUES('draft','project','Draft task','backlog','2026-01-02','2026-01-02')",
            [],
        )?;
        let draft = || -> Result<serde_json::Value> {
            let workspace = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
            workspace["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["id"] == "draft")
                .cloned()
                .context("draft missing")
        };
        let setup = draft()?;
        assert_eq!(
            setup["waiting"],
            "This team needs a check before the task can start."
        );
        assert_eq!(setup["next"], "Queue task");

        {
            let mut db = app.store.lock()?;
            let tx = db.transaction()?;
            let config = serde_json::json!({
                "verification": {"focused": ["Check fixture"], "broad": [], "cleanup": []}
            });
            tx.execute(
                "INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,
                    active_config_revision_id,workflow_id,package_version,upstream_source_hash,overlay_hash,updated_at)
                 VALUES('project','ready','fixture','compatible','config',?1,?2,?3,?4,'2026-01-02')",
                params![
                    trip::WORKFLOW_ID,
                    trip::PACKAGE_VERSION,
                    trip::source_hash(),
                    trip::overlay_hash()
                ],
            )?;
            tx.execute(
                "INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
                    preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at,activated_at)
                 SELECT active_config_revision_id,project_id,1,'activated',?1,'{}','[]',json_extract(?1,'$.verification'),
                    upstream_source_hash,overlay_hash,?2,updated_at,updated_at
                 FROM trip_project_state WHERE project_id='project'",
                params![config.to_string(), crate::store::json_hash(&config)?],
            )?;
            tx.execute_batch(
                "UPDATE projects SET settings_json=json_set(settings_json,'$.trip_config_revision_id','config')
                 WHERE id='project';
                 INSERT INTO trip_verification_checks(id,project_id,config_revision_id,check_key,category,
                    command_kind,executable,arguments_json,cwd,timeout_seconds,acceptance_rows_json,
                    relevant_inputs_json,invalidation_json,original_text)
                 VALUES('check','project','config','focused_1','focused','structured_argv',
                    '/usr/bin/true','[]','.',30,'[]','[]','{}','Check fixture');",
            )?;
            crate::workflow::project_setup::pin_default_trip(&tx, "draft", "2026-01-02")?;
            tx.commit()?;
        }
        let missing_roles = draft()?;
        assert!(
            missing_roles["waiting"].as_str().is_some_and(|message| message.contains(
                "0 of six team members are set. Open the task, choose a team preset and select Queue task."
            )),
            "{missing_roles}"
        );
        assert!(missing_roles["next"].is_null());

        app.store.lock()?.execute_batch(
            "WITH roles(role) AS (VALUES ('manager'),('explorer'),('plan_reviewer'),
                ('implementer'),('code_reviewer'),('final_verifier'))
             INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
             SELECT role,'draft',role,1,json_object('provider','codex','model','fixture','effort','high'),
                '2026-01-02' FROM roles;",
        )?;
        let eligible = draft()?;
        assert!(eligible["waiting"].is_null(), "{eligible}");
        assert_eq!(eligible["next"], "Queue task");
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_explains_queued_tasks_before_the_first_attempt() -> Result<()> {
        let (root, app, _) = control_test_application();
        app.store.lock()?.execute_batch(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('queued','project','Next task','ready','2026-01-02','2026-01-02');
             INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
               VALUES('queued','task','2026-01-02');",
        )?;
        let queued = || -> Result<serde_json::Value> {
            let workspace = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
            assert!(workspace["attention"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["task_id"] != "queued"));
            workspace["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["id"] == "queued")
                .cloned()
                .context("queued task missing")
        };
        let paused = queued()?;
        assert_eq!(paused["next"], "Resume project queue");
        assert!(paused["phase"].is_null());
        app.store
            .lock()?
            .execute("UPDATE projects SET queue_paused=0", [])?;
        let blocked = queued()?;
        assert_eq!(
            blocked["waiting"],
            "This task is waiting for a task it depends on to be completed."
        );
        assert!(blocked["next"].is_null());
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_hides_historical_phases_for_terminal_tasks() -> Result<()> {
        let (root, app, _) = control_test_application();
        for lifecycle in ["done", "cancelled"] {
            app.store.lock()?.execute(
                "UPDATE attempts SET status=?1,phase='awaiting_human_review'",
                [lifecycle],
            )?;
            app.store
                .lock()?
                .execute("UPDATE tasks SET lifecycle=?1", [lifecycle])?;
            let state = crate::workflow::state(&app.store)?;
            let attempt = state.tasks[0].active_attempt.as_ref().unwrap();
            assert_eq!(attempt["phase"], "awaiting_human_review");
            let workspace = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
            assert_eq!(workspace["tasks"][0]["lifecycle"], lifecycle);
            assert_eq!(
                workspace["tasks"][0].get("phase"),
                Some(&serde_json::Value::Null)
            );
        }
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_keeps_older_running_and_taskless_sessions() -> Result<()> {
        let (root, app, binding) = control_test_application();
        app.store.lock()?.execute_batch(
            "WITH RECURSIVE newer(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM newer WHERE n<200)
             INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,
                                  executable_version,transcript_epoch,created_at,updated_at)
             SELECT 'ended-'||n,id,provider,'exited','{}','fixture','epoch-'||n,
                    '2026-01-02T00:00:00Z','2026-01-02T00:00:00Z' FROM newer CROSS JOIN role_generations;
             INSERT INTO provider_validation_batches(id,operation_id,request_hash,preview_hash,
                    selection_json,max_fresh_calls,native_calls_authorized,state,created_at,updated_at)
             VALUES('batch','op','hash','preview','[]',1,1,'running','2026-01-03','2026-01-03');
             INSERT INTO provider_validation_invocations(id,batch_id,ordinal,provider,model,effort,
                    evidence_key,state,created_at,updated_at)
             VALUES('check','batch',0,'codex','fixture','none','key','running','2026-01-03','2026-01-03');
             INSERT INTO sessions(id,provider_validation_invocation_id,provider,status,launch_config_json,
                    executable_version,transcript_epoch,created_at,updated_at)
             VALUES('validation','check','codex','running','{}','fixture','epoch','2026-01-03','2026-01-03');",
        )?;
        let recent = crate::workflow::state(&app.store)?.active_sessions;
        assert_eq!(recent.len(), 201);
        assert_eq!(
            recent
                .iter()
                .filter(|row| row["status"] == "exited")
                .count(),
            200
        );
        assert!(recent
            .iter()
            .any(|row| row["id"] == binding.session_id && row["status"] == "running"));
        let workspace = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
        assert_eq!(workspace["tasks"][0]["truncated"], false);
        let running = workspace["sessions"].as_array().unwrap();
        assert_eq!(running.len(), 2);
        assert_eq!(
            workspace["stop_task_ids"],
            serde_json::json!([null, "task"])
        );
        assert!(running
            .iter()
            .any(|session| session["id"] == binding.session_id && session["task_id"] == "task"));
        assert!(running.contains(&serde_json::json!({
            "id":"validation","task_id":null,"role":null,"provider":"codex","readiness":"unknown"
        })));
        app.store.lock()?.execute_batch(
            "UPDATE sessions SET status='exited';
             INSERT INTO check_runs(id,attempt_id,candidate_hash,executable,arguments_json,cwd,status,created_at)
             VALUES('check-run','attempt','candidate','private-command','[]','/tmp','running','2026-01-03');",
        )?;
        let checking = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
        assert_eq!(checking["stop_task_ids"], serde_json::json!(["task"]));
        assert!(!checking.to_string().contains("private-command"));
        app.store
            .lock()?
            .execute("UPDATE check_runs SET status='finished'", [])?;
        let idle = crate::workflow::desktop_workspace(&app.store, "instance", "boot")?;
        assert_eq!(idle["stop_task_ids"], serde_json::json!([]));
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn chat_inventory_failure_stop_and_close_separate_denial_from_lost_reply() -> Result<()> {
        use serde_json::json;
        let (root, app, listener) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _) = control_test_application();
            let listener = bind(&app)?;
            app.store.lock()?.execute_batch(
                "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason)
                 VALUES('c','epoch','Chat','/fixture','key','boot','open','Recording output.');",
            )?;
            Ok((root, app, listener))
        })
        .await??;
        let key = app.paths.root_key();
        let boot = app.service_boot_id();
        let socket = &app.paths.control_socket;
        let operation = uuid::Uuid::new_v4().to_string();
        let body = json!({"kind":"close","operation_id":operation,"chat_id":"c",
            "epoch":"epoch","expected_version":1});
        let desktop = |path: &str, body| ControlRequest::Desktop {
            instance_key: key.clone(),
            request: DesktopRequest {
                incarnation: boot.into(),
                method: "POST".into(),
                path: path.into(),
                body,
            },
        };
        let close = desktop("/api/chat/command", body.clone());
        let lookup = desktop("/api/chat/close-receipt", body.clone());
        let refused = |response: &serde_json::Value| {
            assert_eq!(response["status"], 409);
            assert_eq!(response["instance_key"], key);
            assert_eq!(response["incarnation"], boot);
            assert_eq!(response["body"]["operation_id"], operation);
            assert_eq!(response["body"]["outcome_unknown"], false);
            assert!(response["body"].get("terminal_refusal").is_none());
        };
        let serve = |stream| {
            let (shutdown, _) = watch::channel(false);
            handle(
                stream,
                app.clone(),
                shutdown,
                json!({"instance_id":"chat"}),
                watch::channel(AtomicBool::new(false)).1,
            )
        };
        let denied = || async {
            let error = serve(accept_control_stream(&listener).await?)
                .await
                .unwrap_err();
            assert!(error.is::<crate::supervisor::ProcessInventoryUnavailable>());
            Ok::<_, anyhow::Error>(())
        };
        app.supervisor
            .fail_process_inventory_for_tests(Some("admission"));
        let stop = ControlRequest::Stop { drain: true };
        let admission_limit = std::time::Duration::from_secs(5);
        let (server, cli) = tokio::time::timeout(admission_limit, async {
            tokio::join!(denied(), request(socket, &stop))
        })
        .await?;
        server?;
        assert!(cli.unwrap_err().to_string().contains("did not send Stop"));
        assert!(!app.is_draining());
        let (server, offline) = tokio::time::timeout(admission_limit, async {
            tokio::join!(denied(), check_desktop_offline(socket))
        })
        .await?;
        server?;
        assert!(
            offline.is_err(),
            "failed admission cannot prove the service stopped"
        );
        let (server, bridge) = tokio::time::timeout(admission_limit, async {
            tokio::join!(
                denied(),
                crate::cli::native_service_request(&app.paths, close.clone())
            )
        })
        .await?;
        server?;
        refused(&bridge?);
        app.supervisor.fail_process_inventory_for_tests(None);

        let (send_proof, proof) = tokio::sync::oneshot::channel();
        let accepted = async {
            let stream = accept_control_stream(&listener).await?;
            let stream = tokio::task::spawn_blocking(move || -> Result<_> {
                let _ = send_proof.send(peer_admission(&stream)?);
                Ok(stream)
            })
            .await??;
            serve(stream).await
        };
        let client = async {
            let mut client = ControlConnection::connect_desktop(socket, &key, boot).await?;
            app.supervisor
                .fail_process_inventory_for_tests(Some("retained"));
            refused(&client.request(&close).await?.result);
            assert!(client.request(&lookup).await.is_err());
            let mut invalid = body.clone();
            invalid["extra"] = true.into();
            assert!(client
                .request(&desktop("/api/chat/command", invalid))
                .await
                .is_err());
            app.supervisor.fail_process_inventory_for_tests(None);
            assert_eq!(
                client.request(&lookup).await?.result["body"],
                json!({"result":null})
            );
            let mut stale = body.clone();
            stale["expected_version"] = 2.into();
            let stale = desktop("/api/chat/command", stale);
            refused(&client.request(&stale).await?.result);
            assert_eq!(
                app.store.lock()?.query_row(
                    "SELECT version FROM chats WHERE id='c' AND state='open'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?,
                1
            );

            // Split the same desktop handler at the effect boundary while the peer is live.
            let admission = proof.await?;
            let mut connection = ConnectionState {
                peer_identity: admission.identity.clone(),
                admission: Some(admission),
                attachment: None,
            };
            let hello = Declaration {
                generation: protocol::GENERATION,
                client_kind: ClientKind::HumanCli,
                required_features: protocol::DESKTOP_FEATURES
                    .iter()
                    .map(|s| (*s).into())
                    .collect(),
            };
            connection.admit_request(&hello, &close)?;
            let ControlRequest::Desktop {
                instance_key,
                request,
            } = close
            else {
                unreachable!()
            };
            let dispatched = dispatch_desktop(
                &app,
                &mut connection,
                &hello,
                instance_key,
                request,
                &Processing::new(&app, ControlWork::Ordinary, None),
            )
            .await?;
            app.supervisor
                .fail_process_inventory_for_tests(Some("after commit"));
            let lost = desktop_reply(&app, &mut connection, dispatched, None)
                .await
                .unwrap_err();
            assert!(lost.to_string().contains("unconfirmed"));
            assert!(lost.is::<crate::supervisor::ProcessInventoryUnavailable>());
            app.supervisor.fail_process_inventory_for_tests(None);
            let mut changed = body.clone();
            changed["epoch"] = "other".into();
            let mismatch = client
                .request(&desktop("/api/chat/close-receipt", changed))
                .await?
                .result;
            assert_eq!(mismatch["status"], 409);
            assert!(mismatch["body"].get("outcome_unknown").is_none());
            let receipt = client.request(&lookup).await?.result;
            assert_eq!(receipt["status"], 200);
            assert_eq!(
                receipt["body"],
                json!({"result":{
                    "operation_id":operation,"entity_kind":"chat","entity_id":"c",
                    "state":"closing","version":2,"detail":{}
                }})
            );
            let db = app.store.lock()?;
            let (count, original): (i64, String) = db.query_row(
                "SELECT count(*),result_json FROM operation_receipts WHERE actor_key='desktop_chat'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(count, 1);
            assert_eq!(
                receipt["body"]["result"],
                serde_json::from_str::<serde_json::Value>(&original)?
            );
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::try_join!(accepted, client)
        })
        .await??;

        // The Mac service uses its original control connection for an installed Stop.
        let installed_stop = async {
            let mut client = ControlConnection::connect(socket).await?;
            let binding = serde_json::from_value(json!({
                "generation":"test", "revision":1, "incarnation":boot
            }))?;
            app.supervisor
                .fail_process_inventory_for_tests(Some("before installed Stop"));
            let deadline = tokio::time::Instant::now() + admission_limit;
            let error = client
                .stop_before(deadline, Some(binding))
                .await
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("process inventory is unavailable"));
            assert!(!app.is_draining());
            Ok::<_, anyhow::Error>(())
        };
        tokio::time::timeout(admission_limit, async {
            tokio::try_join!(
                async { serve(accept_control_stream(&listener).await?).await },
                installed_stop
            )
        })
        .await??;
        drop(listener);
        tokio::fs::remove_dir_all(&app.paths.socket_dir).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn desktop_pause_now_progresses_under_worker_pressure() -> Result<()> {
        use anyhow::ensure;
        use serde_json::{json, Value};
        use tokio::time::{timeout, timeout_at, Duration, Instant};

        fn pause_target<'a>(state: &'a Value, boot: &str) -> Result<(&'a Value, i64)> {
            ensure!(
                state["status"] == 200,
                "preflight status {}",
                state["status"]
            );
            let task = &state["body"]["tasks"][0];
            let version = task["version"].as_i64().context("task version")?;
            let decision = &state["body"]["decisions"][0];
            let controls = &decision["control_policy"]["allowed_controls"];
            ensure!(
                state["body"]["incarnation"] == boot
                    && state["body"]["revision"].is_string()
                    && task["id"] == "task"
                    && task["active_attempt"]["id"] == "attempt"
                    && decision["subject"]["task_id"] == task["id"]
                    && decision["subject"]["attempt_id"] == "attempt"
                    && decision["observed_revision"]["task_version"] == version
                    && controls
                        .as_array()
                        .is_some_and(|c| c.contains(&json!("pause_now"))),
                "preflight did not offer Pause now for the current task"
            );
            Ok((task, version))
        }

        fn report_timing(phase: &str, method: &str, elapsed: Duration, timed_out: bool) {
            eprintln!(
                "desktop_timing phase={phase} method={method} elapsed_us={} timed_out={timed_out}",
                elapsed.as_micros()
            );
        }

        let wait = Duration::from_secs(5);
        let setup = tokio::task::spawn_blocking(|| {
            let (root, app, binding) = control_test_application();
            app.supervisor
                .install_synthetic_attachment_for_tests(binding.clone())?;
            bind(&app).map(|listener| (root, app, binding, listener))
        });
        let (root, app, binding, listener) =
            timeout(wait, setup).await.context("fixture startup")???;
        let (key, boot) = (app.paths.root_key(), app.service_boot_id());
        let socket = &app.paths.control_socket;
        let desktop_request = |method: &str, path: &str, body| ControlRequest::Desktop {
            instance_key: key.clone(),
            request: DesktopRequest {
                incarnation: boot.into(),
                method: method.into(),
                path: path.into(),
                body,
            },
        };
        let desktop_reply = |path: &str, response: ControlResponse| -> Result<_> {
            let reply = response.result;
            ensure!(
                reply["instance_key"] == key && reply["incarnation"] == boot,
                "{path} returned a different service"
            );
            Ok(reply)
        };
        let exchange =
            async |method: &str, path: &str, body, queued: &mut [ControlConnection]| -> Result<_> {
                let pressure = app.blocking_operations.try_acquire_many(16)?;
                ensure!(
                    app.blocking_operations.available_permits() == 0,
                    "partial pressure"
                );
                for peer in &mut *queued {
                    let writer = peer.writer.as_mut().context("queued writer")?;
                    writer
                        .write_all(b"{\"kind\":\"status\",\"extra\":true}\n")
                        .await?;
                }
                timeout(wait, async {
                    while app.control_waiters.available_permits() != 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .context("extended status did not fill the ordinary queue")?;
                let connect = ControlConnection::connect_desktop(socket, &key, boot);
                let mut client = timeout(wait, connect)
                    .await
                    .context("desktop negotiation")??;
                let mut companion = timeout(wait, ControlConnection::connect(socket)).await??;
                let observe = async {
                    let status = companion.request(&ControlRequest::Status).await?.result;
                    ensure!(
                        status["instance"]["instance_id"] == companion.instance_id()
                            && status["instance"]["boot_id"] == boot
                            && status["coordinator"]["draining"] == false,
                        "stale companion status"
                    );
                    let attention = companion
                        .request(&ControlRequest::AttentionSnapshot)
                        .await?;
                    let workspace = companion.request(&ControlRequest::DesktopWorkspace).await?;
                    ensure!(
                        attention.result["state"] == "complete",
                        "incomplete attention"
                    );
                    for snapshot in [attention.result, workspace.result] {
                        ensure!(
                            snapshot["instance_key"] == key
                                && snapshot["incarnation"] == boot
                                && snapshot["revision"]
                                    .as_str()
                                    .is_some_and(|r| r.parse::<u64>().is_ok()),
                            "stale companion snapshot"
                        );
                    }
                    Ok::<_, anyhow::Error>(())
                };
                let request = desktop_request(method, path, body);
                let mut pending = std::pin::pin!(client.request(&request));
                let limit = Duration::from_millis(1_000);
                let desktop = async {
                    let start = Instant::now();
                    let first = timeout(limit, &mut pending).await;
                    let elapsed = start.elapsed();
                    let timely = first.is_ok() && elapsed <= limit;
                    (first, elapsed, timely)
                };
                let ((first, elapsed, timely), observed) =
                    tokio::join!(desktop, timeout(wait, observe));
                drop(pressure);
                report_timing("loaded", method, elapsed, first.is_err());
                // Settle the original frame to expose both waits without resending a mutation.
                let response = match first {
                    Ok(reply) => reply?,
                    Err(_) => timeout(wait, pending)
                        .await
                        .with_context(|| format!("{path} did not settle after timeout"))??,
                };
                let reply = desktop_reply(path, response)?;
                observed.context("companion reads stalled under pressure")??;
                for peer in queued {
                    let reader = peer.reader.as_mut().context("queued reader")?;
                    let line =
                        read_control_message(reader, MAX_CONTROL_RESPONSE_BYTES, "queued status")
                            .await?
                            .context("lost queued status")?;
                    let status: ControlResponse = serde_json::from_slice(&line)?;
                    ensure!(status.ok && status.result["instance"]["boot_id"] == boot);
                }
                Ok((reply, timely))
            };
        let trial = async {
            {
                let deadline = Instant::now() + wait;
                let connect = ControlConnection::connect_desktop(socket, &key, boot);
                let mut client = timeout_at(deadline, connect)
                    .await
                    .context("initial desktop negotiation")??;
                let request = desktop_request("GET", "/api/state", json!(null));
                let start = Instant::now();
                let first = timeout_at(deadline, client.request(&request)).await;
                let end = Instant::now();
                report_timing("initial", "GET", end - start, first.is_err());
                let response = first.context("initial desktop state")??;
                ensure!(end <= deadline, "initial state exceeded setup budget");
                let state = desktop_reply("/api/state", response)?;
                pause_target(&state, boot)?;
            }
            let mut watcher =
                ControlConnection::connect_for_kind(socket, ClientKind::Attachment).await?;
            let attached = watcher
                .request(&ControlRequest::Attach {
                    session_id: binding.session_id.clone(),
                    owner_id: "observer".into(),
                    seconds: 30,
                    takeover: false,
                    view_only: true,
                    expected_binding: None,
                    cmux_route_id: None,
                    cmux_surface_route_id: None,
                    cmux_binding_revision: None,
                })
                .await?;
            ensure!(attached.result["mode"] == "watch");
            let mut peers = Vec::new();
            for _ in 1..MAX_CONTROL_CONNECTIONS {
                peers.push(ControlConnection::connect(socket).await?);
            }
            let (queued, idle) = peers.split_at_mut(16);
            for peer in &mut *idle {
                let writer = peer.writer.as_mut().context("idle writer")?;
                writer.write_all(b" ").await?;
            }
            let (state, preflight) = exchange("GET", "/api/state", json!(null), queued).await?;
            let (task, version) = pause_target(&state, boot)?;
            // Reconnecting before all partial lines finish can displace another reader.
            let mut released = 0;
            for peer in &mut *idle {
                match peer.request(&ControlRequest::Status).await {
                    Ok(status) => ensure!(status.result["instance"]["boot_id"] == boot),
                    Err(error) => {
                        ensure!(peer.is_poisoned(), "idle status refused: {error}");
                        released += 1;
                    }
                }
            }
            ensure!(
                released == 2,
                "two waiting sockets displaced {released} readers"
            );
            for peer in idle {
                if peer.is_poisoned() {
                    *peer = ControlConnection::connect(socket).await?;
                }
            }
            let operation = uuid::Uuid::new_v4().to_string();
            let command = json!({"kind":"control","action":"pause_now","payload":{},
                "task_id":task["id"],"expected_version":version,"operation_id":operation});
            let (reply, pause) = exchange("POST", "/api/command", command, queued).await?;
            let body = &reply["body"];
            ensure!(
                reply["status"] == 200,
                "pause_now status {}, on time {pause}, confirmed refusal {}",
                reply["status"],
                body["operation_id"] == operation
                    && body["outcome_unknown"] == false
                    && body["error"].as_str().is_some_and(|s| !s.is_empty())
            );
            let expected = json!({"operation_id":operation,"entity_kind":"task","entity_id":task["id"],
                "state":"control_requested","version":version + 1,"detail":{}});
            ensure!(
                *body == json!({"result":expected}),
                "unexpected pause_now receipt"
            );
            let store = app.store.clone();
            let saved = tokio::task::spawn_blocking(move || -> Result<_> {
                let (count, receipt): (i64, String) = store.lock()?.query_row(
                    "SELECT count(*),coalesce(r.result_json,'null') FROM operation_receipts r
                     JOIN controls c ON c.requested_operation_id=r.operation_id
                     WHERE r.operation_id=?1 AND r.actor_key='human_control'
                       AND r.operation_kind='human_command' AND c.attempt_id='attempt'
                       AND c.kind='pause_now' AND c.state='requested' AND c.expected_version=?2",
                    params![operation, version],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                Ok(count == 1 && serde_json::from_str::<serde_json::Value>(&receipt)? == expected)
            });
            ensure!(
                timeout(wait, saved).await???,
                "expected one matching receipt and control"
            );
            let detach = ControlRequest::AttachmentDetach {
                return_keyboard: false,
            };
            ensure!(watcher.request(&detach).await?.result["detached"] == true);
            ensure!(preflight && pause,
                "Replies within 1,000 ms under pressure were GET state={preflight}, POST pause_now={pause}");
            Ok::<_, anyhow::Error>(())
        };
        let (shutdown, _) = watch::channel(false);
        let instance = json!({"instance_id":"fixture","boot_id":boot,
            "data_dir":app.paths.root,"control_socket":socket});
        let service = serve_bound(app.clone(), shutdown.clone(), instance, listener);
        let (served, result) = tokio::join!(timeout(wait * 6, service), async {
            let result = timeout(wait * 5, trial)
                .await
                .context("listener pressure trial");
            shutdown.send_replace(true);
            result?
        });
        timeout(wait, tokio::fs::remove_dir_all(&app.paths.socket_dir)).await??;
        timeout(wait, tokio::fs::remove_dir_all(root)).await??;
        served.context("control listener failed to drain")??;
        result
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn desktop_control_binds_mutation_and_replays_the_committed_receipt() -> Result<()> {
        let (root, app, listener) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _) = control_test_application();
            let listener = bind(&app)?;
            Ok((root, app, listener))
        })
        .await??;
        let accepted = async {
            let stream = accept_control_stream(&listener).await?;
            let (shutdown, _) = watch::channel(false);
            let instance = serde_json::json!({"instance_id":"dashboard"});
            let (_, release) = watch::channel(AtomicBool::new(false));
            handle(stream, app.clone(), shutdown, instance, release).await
        };
        let client = async {
            let key = app.paths.root_key();
            let boot = app.service_boot_id();
            let mut client =
                ControlConnection::connect_desktop(&app.paths.control_socket, &key, boot).await?;
            let operation = uuid::Uuid::new_v4().to_string();
            let pause = |instance_key: &str, incarnation: &str| ControlRequest::Desktop {
                instance_key: instance_key.into(),
                request: DesktopRequest {
                    incarnation: incarnation.into(),
                    method: "POST".into(),
                    path: "/api/command".into(),
                    body: serde_json::json!({
                        "kind":"set_queue_paused","project_id":"project","expected_version":1,
                        "operation_id":operation,"paused":true
                    }),
                },
            };
            for denied in [pause("wrong", boot), pause(&key, "dashboard")] {
                let error = client.request(&denied).await.unwrap_err();
                assert!(error.to_string().contains("instance or service changed"));
            }
            let workers = app.blocking_operations.try_acquire_many(16)?;
            let queued = app.control_waiters.try_acquire_many(16)?;
            let refused = client
                .request_with_timeout(&pause(&key, boot), std::time::Duration::from_secs(5))
                .await?;
            drop((queued, workers));
            assert_eq!(refused.result["status"], 409);
            let body = &refused.result["body"];
            assert_eq!(body["operation_id"], operation);
            assert_eq!(body["outcome_unknown"], false);
            assert_eq!(body["error"], ControlQueueFull.to_string());
            assert!(body.get("terminal_refusal").is_none());
            let state = ControlRequest::Desktop {
                instance_key: key.clone(),
                request: DesktopRequest {
                    incarnation: boot.into(),
                    method: "GET".into(),
                    path: "/api/state".into(),
                    body: serde_json::Value::Null,
                },
            };
            let before = client.request(&state).await?.result;
            assert_eq!(before["body"]["incarnation"], boot);
            assert!(before["body"]["revision"].is_string());
            assert_eq!(before["body"]["projects"][0]["version"], 1);
            for _ in 0..2 {
                let response = client.request(&pause(&key, boot)).await?.result;
                assert_eq!(response["instance_key"], key);
                assert_eq!(response["incarnation"], boot);
                assert_eq!(response["status"], 200);
                assert_eq!(response["body"]["result"]["operation_id"], operation);
                assert_eq!(response["body"]["result"]["state"], "paused");
            }
            let after = client.request(&state).await?.result;
            assert_eq!(after["body"]["projects"][0]["version"], 2);
            assert_eq!(after["body"]["projects"][0]["queue_paused"], true);
            let chat_operation = uuid::Uuid::new_v4().to_string();
            let chat = |path: &str, body: serde_json::Value| ControlRequest::Desktop {
                instance_key: key.clone(),
                request: DesktopRequest {
                    incarnation: boot.into(),
                    method: "POST".into(),
                    path: path.into(),
                    body,
                },
            };
            let set_limits = |id: &str, limit: i64| {
                chat(
                    "/api/chat/command",
                    serde_json::json!({
                        "kind":"limits","operation_id":id,"expected_version":1,
                        "open_limit":limit,"per_chat_bytes":1048576,"total_bytes":2097152,"trim_key":null
                    }),
                )
            };
            for _ in 0..2 {
                let response = client
                    .request(&set_limits(&chat_operation, 2))
                    .await?
                    .result;
                assert_eq!(response["status"], 200);
                let receipt = &response["body"]["result"];
                assert_eq!(receipt["operation_id"], chat_operation);
                assert_eq!(receipt["entity_kind"], "chat_settings");
                assert_eq!(receipt["version"], 2);
                assert_eq!(receipt["state"], "saved");
            }
            let stale = uuid::Uuid::new_v4().to_string();
            let open = uuid::Uuid::new_v4().to_string();
            let denied = chat(
                "/api/chat/command",
                serde_json::json!({
                    "kind":"open","operation_id":open,"expected_version":2,"title":"Personal",
                    "project_id":null,"project_review":null,"text_only":true,
                    "path":"/private-example","allow_limited":false
                }),
            );
            for (request, id, unknown) in [
                (set_limits(&chat_operation, 3), &chat_operation, true),
                (set_limits(&stale, 3), &stale, false),
                (denied, &open, false),
            ] {
                let response = client.request(&request).await?.result;
                assert_eq!(response["status"], 409);
                let body = &response["body"];
                assert_eq!(body["operation_id"], id.as_str());
                assert_eq!(body["outcome_unknown"], unknown);
                assert!(body.get("terminal_refusal").is_none());
                assert!(!body["error"].as_str().unwrap().contains("/private-example"));
            }
            let review = serde_json::json!({"version":2,"repository_path":"/tmp/project",
                "repository_identity":"control-g14-project","display_name":"project"});
            assert_eq!(
                app.store.lock()?.execute(
                    "UPDATE projects SET repository_path='/tmp/relinked',version=version+1
                 WHERE id='project' AND version=?1 AND repository_path=?2
                 AND repository_identity=?3 AND display_name=?4 AND internal_purpose IS NULL",
                    params![
                        review["version"].as_i64(),
                        review["repository_path"].as_str(),
                        review["repository_identity"].as_str(),
                        review["display_name"].as_str()
                    ],
                )?,
                1
            );
            for (field, consent, reason) in [
                ("keyboard_requested", false, "Invalid chat request"),
                ("text_only", true, "folder changed"),
            ] {
                let id = uuid::Uuid::new_v4().to_string();
                let relink = chat(
                    "/api/chat/command",
                    serde_json::json!({
                        "kind":"open","operation_id":id,"expected_version":2,
                        "title":"Reviewed project","project_id":"project","path":null,
                        "project_review":review,"allow_limited":true,(field):consent
                    }),
                );
                let refused = client.request(&relink).await?.result;
                assert_eq!(refused["status"], 409);
                assert_eq!(refused["body"]["operation_id"], id);
                assert_eq!(refused["body"]["outcome_unknown"], false);
                assert!(refused["body"]["error"].as_str().unwrap().contains(reason));
            }
            let snapshot = client.request(&state).await?.result;
            assert_eq!(snapshot["body"]["chat"]["open_limit"], 2);
            assert_eq!(snapshot["body"]["chat"]["version"], 2);
            assert_eq!(snapshot["body"]["chat"]["rows"], serde_json::json!([]));
            app.store.lock()?.execute_batch(
                "INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason,used_bytes,dropped_bytes,gaps,frame_count)
                 VALUES('recording','epoch','Personal','/synthetic','key','boot','closed','Done',4,3,1,2);
                 INSERT INTO chat_output(chat_id,offset,bytes) VALUES('recording',0,x'6162'),('recording',5,x'6364');"
            )?;
            let read = |cursor: i64| {
                chat(
                    "/api/chat/read",
                    serde_json::json!({
                        "chat_id":"recording","epoch":"epoch","mode":"recording","cursor":cursor
                    }),
                )
            };
            for (cursor, next, data, gap, more) in
                [(0, 2, "YWI=", false, true), (2, 7, "Y2Q=", true, false)]
            {
                let response = client.request(&read(cursor)).await?.result;
                assert_eq!(response["status"], 200);
                assert_eq!(
                    response["body"],
                    serde_json::json!({
                        "chat_id":"recording","epoch":"epoch","cursor":cursor,"next":next,
                        "data":data,"gap":gap,"more":more
                    })
                );
            }
            assert_eq!(client.request(&read(0)).await?.result["status"], 200);
            let before = client.request(&state).await?.result;
            app.store.lock()?.execute(
                "UPDATE chats SET gaps=gaps+1,attachment_revision=attachment_revision+1 WHERE id='recording'", []
            )?;
            assert_eq!(client.request(&read(2)).await?.result["status"], 409);
            let refreshed = client.request(&state).await?.result;
            assert_ne!(before["body"]["revision"], refreshed["body"]["revision"]);
            let row = &refreshed["body"]["chat"]["rows"][0];
            assert_eq!(row["attachment_revision"], 1);
            assert_eq!(row["gaps"], 2);
            assert_eq!(row["keyboard_available"], false);
            assert!(row["keyboard_reason"]
                .as_str()
                .is_some_and(|s| !s.is_empty()));
            app.store
                .lock()?
                .execute("UPDATE chats SET paused=1 WHERE id='recording'", [])?;
            let paused = client.request(&state).await?.result;
            assert_eq!(client.request(&read(0)).await?.result["status"], 200);
            app.store.lock()?.execute(
                "UPDATE chats SET dropped_bytes=dropped_bytes+4,gaps=gaps+1 WHERE id='recording'",
                [],
            )?;
            let page = client.request(&read(2)).await?.result;
            assert_eq!(page["body"]["data"], "Y2Q=");
            assert_eq!(page["body"]["more"], true);
            app.store.lock()?.execute(
                "UPDATE chats SET dropped_bytes=dropped_bytes+3 WHERE id='recording'",
                [],
            )?;
            let tail = client.request(&read(7)).await?.result;
            assert_eq!(tail["body"]["gap"], true);
            assert_eq!(tail["body"]["next"], 14);
            assert_eq!(tail["body"]["more"], false);
            let telemetry = client.request(&state).await?.result;
            assert_eq!(paused["body"]["revision"], telemetry["body"]["revision"]);
            assert_eq!(telemetry["body"]["chat"]["rows"][0]["dropped_bytes"], 10);
            assert_eq!(client.request(&read(0)).await?.result["status"], 200);
            app.store.lock()?.execute(
                "UPDATE chat_output SET bytes=x'7879' WHERE chat_id='recording' AND offset=0",
                [],
            )?;
            assert_eq!(client.request(&read(2)).await?.result["status"], 409);
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(accepted, client)?;
        drop(listener);
        tokio::fs::remove_dir_all(&app.paths.socket_dir).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn desktop_workspace_admits_only_an_unattached_human() -> Result<()> {
        let (root, app, binding, listener) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, binding) = control_test_application();
            app.supervisor
                .install_synthetic_attachment_for_tests(binding.clone())?;
            let listener = bind(&app)?;
            Ok((root, app, binding, listener))
        })
        .await??;
        for kind in [ClientKind::HumanCli, ClientKind::Attachment] {
            let accepted = async {
                let stream = accept_control_stream(&listener).await?;
                let (shutdown, _) = watch::channel(false);
                let instance = serde_json::json!({
                    "instance_id": uuid::Uuid::new_v4().to_string(),
                    "boot_id": app.service_boot_id(),
                    "data_dir": app.paths.root,
                });
                let (_, release) = watch::channel(AtomicBool::new(false));
                handle(stream, app.clone(), shutdown, instance, release).await
            };
            let client = async {
                let mut client =
                    ControlConnection::connect_for_kind(&app.paths.control_socket, kind).await?;
                let expected = if kind == ClientKind::HumanCli {
                    for _ in 0..2 {
                        let status = client.request(&ControlRequest::Status).await?.result;
                        let instance = &status["instance"];
                        assert_eq!(instance["instance_id"], client.instance_id());
                        assert_eq!(instance["boot_id"], app.service_boot_id());
                        assert_eq!(instance["data_dir"], serde_json::json!(app.paths.root));
                        assert_eq!(status["coordinator"]["draining"], false);
                        let attention = client.request(&ControlRequest::AttentionSnapshot).await?;
                        let workspace = client.request(&ControlRequest::DesktopWorkspace).await?;
                        for reply in [&attention.result, &workspace.result] {
                            assert_eq!(reply["instance_key"], app.paths.root_key());
                            assert_eq!(reply["incarnation"], instance["boot_id"]);
                        }
                        assert!(attention.result["entries"].is_array());
                        assert_eq!(workspace.result["sessions"][0]["id"], binding.session_id);
                    }
                    client
                        .request(&ControlRequest::Attach {
                            session_id: binding.session_id.clone(),
                            owner_id: "observer".into(),
                            seconds: 30,
                            takeover: false,
                            view_only: true,
                            expected_binding: None,
                            cmux_route_id: None,
                            cmux_surface_route_id: None,
                            cmux_binding_revision: None,
                        })
                        .await?;
                    "An attached connection cannot read the native workspace"
                } else {
                    "Attachment clients may only use attachment requests"
                };
                let refused = client
                    .request(&ControlRequest::DesktopWorkspace)
                    .await
                    .unwrap_err();
                assert_eq!(refused.to_string(), expected);
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(accepted, client)?;
        }
        drop(listener);
        tokio::fs::remove_dir_all(&app.paths.socket_dir).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_requires_native_negotiation_and_retained_peer_proof() -> Result<()> {
        let (root, app, _) = control_test_application();
        let mut connection = ConnectionState {
            admission: None,
            peer_identity: PeerProcessIdentity::new(1, "fixture".into()).unwrap(),
            attachment: None,
        };
        let mut hello = Declaration {
            generation: protocol::GENERATION,
            client_kind: ClientKind::HumanCli,
            required_features: vec!["control_requests_v1".into()],
        };
        let request = ControlRequest::DesktopWorkspace;
        let denied = connection.admit_request(&hello, &request).unwrap_err();
        assert!(denied.to_string().contains("native_companion_v1"));
        hello.required_features.push("native_companion_v1".into());
        connection.admit_request(&hello, &request)?;
        let (shutdown, _) = watch::channel(false);
        let missing = dispatch(
            request,
            &app,
            &shutdown,
            &serde_json::Value::Null,
            &mut connection,
        )
        .unwrap_err();
        assert!(missing.to_string().contains("audit-token admission proof"));
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_chat_workspace_review_requires_negotiated_features() -> Result<()> {
        use crate::server::web_operation_tests::{server_test_application, server_test_repository};
        use futures_util::FutureExt;
        use serde_json::{json, Value};

        let (root, app, _, _) = server_test_application();
        std::fs::remove_dir(&app.paths.socket_dir)?;
        let repo = server_test_repository(&root.canonicalize()?, 1);
        app.store.lock()?.execute(
            "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at,version)
             VALUES('review','Review',?1,?2,?3,'now','now',3)",
            params![repo.root.to_str().unwrap(), repo.identity, repo.head],
        )?;
        let peer = PeerProcessIdentity::new(1, "fixture".into()).unwrap();
        let send = |features: &[&str],
                    version: i64,
                    project_version: i64|
         -> Result<(u16, Value)> {
            let features: Vec<String> = features.iter().map(|&feature| feature.into()).collect();
            let request = DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "POST".into(),
                path: "/api/workspace/chat-review".into(),
                body: json!({"version": version, "project_id": "review",
                    "project_version": project_version, "checkout_id": null}),
            };
            let peer = DesktopPeer(&peer);
            let response = crate::server::desktop::authenticated(&app, &features, request, peer);
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), 65536)
                .now_or_never()
                .unwrap()?;
            Ok((status, serde_json::from_slice(&body)?))
        };
        let desktop = protocol::DESKTOP_FEATURE;
        let workspace = protocol::WORKSPACE_SETUP_FEATURE;
        for present in [desktop, workspace] {
            let (status, refused) = send(&[present], 1, 3)?;
            assert_eq!(status, 409, "only {present}");
            let reason = &refused["protocol_error"]["reason"];
            assert_eq!(reason, "missing_required_feature", "only {present}");
        }
        let (status, review) = send(&[desktop, workspace], 1, 3)?;
        assert_eq!(status, 200);
        assert_eq!(review["version"], 1);
        assert_eq!(review["project_id"], "review");
        assert_eq!(review["project_version"], 3);
        assert_eq!(review.get("checkout_id"), Some(&Value::Null));
        let current = &review["checkouts"][0];
        assert_eq!(current["current"], true);
        assert_eq!(current["path"], repo.root.to_str().unwrap());
        assert_eq!(current["head"], repo.head);
        let id = current["id"].as_str().unwrap();
        assert!(id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        let (status, stale) = send(&[desktop, workspace], 1, 2)?;
        assert_eq!(status, 409);
        assert_eq!(
            stale["error"],
            "The project changed or is unavailable. Refresh and review the selection."
        );
        assert_eq!(send(&[desktop, workspace], 2, 3)?.0, 400);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn desktop_body_retains_its_permit_only_when_already_buffered() {
        use axum::body::{Body, Bytes};
        use futures_util::{stream, FutureExt};

        let capacity = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = || Some(Arc::clone(&capacity).try_acquire_owned().unwrap());

        let (bytes, retained) = collect_desktop_body(Body::from("{}"), permit())
            .now_or_never()
            .unwrap()
            .unwrap();
        assert_eq!(&bytes[..], b"{}");
        assert!(retained.is_some());
        assert_eq!(capacity.available_permits(), 0);
        drop(retained);

        let pending = Body::from_stream(stream::pending::<std::io::Result<Bytes>>());
        let mut suspended = Box::pin(collect_desktop_body(pending, permit()));
        assert!(suspended.as_mut().now_or_never().is_none());
        assert_eq!(capacity.available_permits(), 1);
        drop(suspended);
        assert_eq!(capacity.available_permits(), 1);

        let lost = Body::from_stream(stream::iter([Err::<Bytes, _>(std::io::Error::other(
            "lost",
        ))]));
        let oversized = Body::from(vec![b' '; MAX_CONTROL_RESPONSE_BYTES + 1]);
        for body in [lost, oversized] {
            let error = collect_desktop_body(body, permit())
                .now_or_never()
                .unwrap()
                .unwrap_err();
            assert!(error.to_string().contains("Desktop response unavailable"));
            assert_eq!(capacity.available_permits(), 1);
        }
    }

    #[tokio::test]
    async fn desktop_control_requires_opt_in_and_an_unattached_human() -> Result<()> {
        let (root, app, binding) = tokio::task::spawn_blocking(control_test_application).await?;
        let mut connection = ConnectionState {
            admission: None,
            peer_identity: PeerProcessIdentity::new(1, "fixture".into()).unwrap(),
            attachment: None,
        };
        let request = ControlRequest::Desktop {
            instance_key: app.paths.root_key(),
            request: DesktopRequest {
                incarnation: app.service_boot_id().into(),
                method: "GET".into(),
                path: "/api/state".into(),
                body: serde_json::Value::Null,
            },
        };
        let mut hello = Declaration {
            generation: protocol::GENERATION,
            client_kind: ClientKind::HumanCli,
            required_features: vec!["control_requests_v1".into(), "native_companion_v1".into()],
        };
        let missing = connection.admit_request(&hello, &request).unwrap_err();
        assert!(missing.to_string().contains("native_desktop_v1"));
        hello.required_features.push("native_desktop_v1".into());
        connection.admit_request(&hello, &request)?;
        if let ControlRequest::Desktop {
            instance_key,
            request,
        } = request.clone()
        {
            let error = desktop_frame(
                &app,
                &mut connection,
                &hello,
                instance_key,
                request,
                Processing::new(&app, ControlWork::DesktopState, None),
            )
            .await
            .unwrap_err();
            assert!(error.to_string().contains("audit-token admission proof"));
        }
        let mut reads = request.clone();
        if let ControlRequest::Desktop { request, .. } = &mut reads {
            request.method = "POST".into();
            request.path = application_reads::ADMIN_PATH.into();
        }
        let declare = |client_kind, features: &[&str]| Declaration {
            generation: protocol::GENERATION,
            client_kind,
            required_features: features.iter().map(|f| f.to_string()).collect(),
        };
        let admin = declare(ClientKind::HumanCli, protocol::READ_ADMIN_FEATURES);
        assert!(protocol::validate(&admin, ClientKind::HumanCli).is_ok());
        connection.admit_request(&admin, &reads)?;
        assert!(connection.admit_request(&admin, &request).is_err());
        for missing in protocol::READ_ADMIN_FEATURES {
            let mut partial = declare(ClientKind::HumanCli, protocol::READ_ADMIN_FEATURES);
            partial.required_features.retain(|f| f != missing);
            assert!(connection.admit_request(&partial, &reads).is_err());
            // Without read_admin_v1 this is an ordinary desktop declaration.
            assert_eq!(
                protocol::validate(&partial, ClientKind::HumanCli).is_ok(),
                *missing == protocol::READ_ADMIN_FEATURE
            );
        }
        for (features, accepted) in [
            (&["application_reads_v1"][..], true),
            (&[][..], false),
            (&["application_reads_v1", "control_requests_v1"][..], false),
        ] {
            let reader = declare(ClientKind::SharedReader, features);
            let validated = protocol::validate(&reader, ClientKind::SharedReader);
            assert_eq!(validated.is_ok(), accepted);
        }
        let reader = declare(
            ClientKind::SharedReader,
            ClientKind::SharedReader.features(),
        );
        for generic in [&request, &reads] {
            let refused = connection.admit_request(&reader, generic).unwrap_err();
            assert!(refused.to_string().contains("Shared readers"));
        }
        connection.attachment = Some(ConnectionAttachment {
            output: AttachmentOutput::default(),
            binding,
            owner_id: "observer".into(),
            lease: None,
            cmux_route_id: None,
            cmux_surface_route_id: None,
            cmux_binding_revision: None,
        });
        let attached = connection.admit_request(&hello, &request).unwrap_err();
        assert!(attached.to_string().contains("attached connection"));
        hello.client_kind = ClientKind::Attachment;
        let denied = connection.admit_request(&hello, &request).unwrap_err();
        assert!(denied.to_string().contains("Attachment clients"));
        tokio::fs::remove_dir(&app.paths.socket_dir).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn desktop_workspace_explains_an_older_native_service_refusal() {
        let refused = br#"{"ok":false,"result":null,"error":"malformed control request"}"#;
        let error = decode_workspace_response(refused).unwrap_err();
        assert!(error
            .to_string()
            .contains("does not support the native workspace"));
    }

    #[tokio::test]
    async fn desktop_status_distinguishes_protocol_refusal_from_absence() -> Result<()> {
        let (root, app, listener) = tokio::task::spawn_blocking(|| -> Result<_> {
            let (root, app, _) = control_test_application();
            let listener = bind(&app)?;
            Ok((root, app, listener))
        })
        .await??;
        let socket = &app.paths.control_socket;
        let refuse = async {
            let (reader, mut writer) = accept_control_stream(&listener).await?.into_split();
            let mut reader = BufReader::new(reader);
            let frame = read_control_message(&mut reader, MAX_CONTROL_REQUEST_BYTES, "hello")
                .await?
                .context("missing desktop handshake")?;
            let hello: Hello = serde_json::from_slice(&frame)?;
            assert!(!hello
                .declaration
                .required_features
                .iter()
                .any(|f| f == protocol::DESKTOP_FEATURE));
            assert!(hello
                .declaration
                .required_features
                .iter()
                .any(|feature| feature == protocol::NATIVE_COMPANION_FEATURE));
            let error = protocol::ProtocolError::new("missing_required_feature", None);
            write_protocol_response(
                &mut writer,
                &serde_json::json!({"ok":false,"protocol_error":error}),
            )
            .await
        };
        let (sent, result) = tokio::join!(
            tokio::time::timeout(std::time::Duration::from_secs(5), refuse),
            check_desktop_offline(socket)
        );
        sent??;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Protocol negotiation refused (missing_required_feature)"));
        for generation in [1, 2, 3, 4, 5] {
            let old_generation = async {
                let (reader, mut writer) = accept_control_stream(&listener).await?.into_split();
                let mut reader = BufReader::new(reader);
                let frame =
                    read_control_message(&mut reader, protocol::MAX_DECLARATION_BYTES, "hello")
                        .await?
                        .context("missing client handshake")?;
                let hello: Hello = serde_json::from_slice(&frame)?;
                assert_eq!(hello.declaration.generation, 6);
                let mut descriptor =
                    protocol::Descriptor::new("older".into(), ClientKind::HumanCli);
                descriptor.generation = generation;
                write_protocol_response(
                    &mut writer,
                    &serde_json::json!({"ok":true,"descriptor":descriptor}),
                )
                .await?;
                assert!(
                    read_control_message(&mut reader, MAX_CONTROL_REQUEST_BYTES, "request")
                        .await?
                        .is_none()
                );
                Ok::<_, anyhow::Error>(())
            };
            let (sent, refused) = tokio::join!(
                tokio::time::timeout(std::time::Duration::from_secs(5), old_generation),
                ControlConnection::connect(socket)
            );
            sent??;
            assert!(refused
                .err()
                .context("accepted an older generation")?
                .to_string()
                .contains("incompatible protocol"));
        }
        let older_peer = async {
            let (reader, mut writer) = accept_control_stream(&listener).await?.into_split();
            let mut reader = BufReader::new(reader);
            let frame = read_control_message(&mut reader, protocol::MAX_DECLARATION_BYTES, "hello")
                .await?
                .context("missing desktop handshake")?;
            let hello: Hello = serde_json::from_slice(&frame)?;
            assert!(hello
                .declaration
                .required_features
                .iter()
                .any(|f| f == protocol::DESKTOP_FEATURE));
            let old = protocol::Descriptor::new("older".into(), ClientKind::HumanCli);
            write_protocol_response(
                &mut writer,
                &serde_json::json!({"ok":true,"descriptor":old}),
            )
            .await
        };
        let (sent, refused) = tokio::join!(
            older_peer,
            ControlConnection::connect_desktop(socket, "key", "boot")
        );
        sent?;
        assert!(refused
            .err()
            .context("accepted old service")?
            .to_string()
            .contains("incompatible protocol"));
        drop(listener);
        tokio::fs::remove_dir_all(&app.paths.socket_dir).await?;
        check_desktop_offline(socket).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn transcript_request_rejects_outside_path_without_mutating_sentinel() {
        let (root, app, _) = control_test_application();
        let outside = root.join("outside.jsonl");
        let sentinel = b"malformed control transcript sentinel";
        std::fs::write(&outside, sentinel).unwrap();
        let (shutdown, _) = watch::channel(false);
        let mut connection = ConnectionState {
            admission: None,
            peer_identity: PeerProcessIdentity::new(1, "control-transcript-test".into()).unwrap(),
            attachment: None,
        };
        let _error = dispatch(
            ControlRequest::CapabilityTranscript {
                session_id: "../outside".to_owned(),
                after_epoch: None,
                after_sequence: 0,
                limit_bytes: 1024,
            },
            &app,
            &shutdown,
            &serde_json::json!({}),
            &mut connection,
        )
        .unwrap_err();
        assert_eq!(std::fs::read(&outside).unwrap(), sentinel);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_control_reserves_workers_only_for_exact_requests() {
        use serde_json::json;
        let companion = Declaration {
            generation: protocol::GENERATION,
            client_kind: ClientKind::HumanCli,
            required_features: vec![protocol::NATIVE_COMPANION_FEATURE.into()],
        };
        let work = |frame| {
            let bytes = serde_json::to_vec(&frame).unwrap();
            let (request, exact, _) = decode_control_request(&bytes).unwrap();
            ControlWork::for_request(&request, exact, &companion, false)
        };
        let plain = Declaration {
            generation: protocol::GENERATION,
            client_kind: ClientKind::HumanCli,
            required_features: vec!["control_requests_v1".into()],
        };
        for kind in ["status", "attention_snapshot", "desktop_workspace"] {
            let frame = json!({"kind":kind});
            let request = serde_json::from_value(frame.clone()).unwrap();
            assert_eq!(work(frame), ControlWork::DesktopState);
            assert_eq!(
                work(json!({"kind":kind,"extra":null})),
                ControlWork::Ordinary
            );
            assert_eq!(
                ControlWork::for_request(&request, true, &plain, false),
                ControlWork::Ordinary
            );
            assert_eq!(
                ControlWork::for_request(&request, true, &companion, true),
                ControlWork::Ordinary
            );
        }
        let desktop = |method: &str, path: &str, body| {
            json!({"kind":"desktop","instance_key":"key","request":{
                "method":method,"path":path,"incarnation":"boot","body":body}})
        };
        let state = desktop("GET", "/api/state", json!(null));
        assert_eq!(work(state), ControlWork::DesktopState);
        for request in [
            desktop("GET", "/api/state", json!({})),
            desktop("GET", "/api/state?poll", json!(null)),
            json!({"kind":"stop","drain":true}),
            json!({"kind":"state"}),
        ] {
            assert_eq!(work(request), ControlWork::Ordinary);
        }
        let cli = |body: &serde_json::Value| json!({"kind":"human_command","command":body});
        let post = |body: &serde_json::Value| desktop("POST", "/api/command", body.clone());
        for (decision, lifetime, gated) in [
            ("always_approve", Some("session"), true),
            ("always_approve", Some("project"), true),
            ("approve_once", None, false),
            ("deny", None, false),
        ] {
            let body = json!({"kind":"decide_permission","request_id":"r","operation_id":"op",
                "expected_revision":1,"decision":decision,"lifetime":lifetime,"extra":true});
            for frame in [cli(&body), post(&body)] {
                let bytes = serde_json::to_vec(&frame).unwrap();
                assert_eq!(decode_control_request(&bytes).unwrap().2, gated);
                assert_eq!(work(frame), ControlWork::Ordinary);
            }
        }
        for action in ["pause_now", "cancel"] {
            let body = json!({"kind":"control","task_id":"task","expected_version":1,
                "operation_id":"op","action":action,"payload":{}});
            assert_eq!(work(cli(&body)), ControlWork::TaskStop);
            assert_eq!(work(post(&body)), ControlWork::TaskStop);
            for other in [
                desktop("GET", "/api/command", body.clone()),
                desktop("POST", "/api/chat/command", body.clone()),
            ] {
                assert_eq!(work(other), ControlWork::Ordinary);
            }
            let mut extended = post(&body);
            extended["extra"] = true.into();
            assert_eq!(work(extended), ControlWork::Ordinary);
            for (key, value) in [
                ("extra", json!(true)),
                ("action", json!("pause_after_role")),
                ("payload", json!({"queued_probe":"probe"})),
            ] {
                let mut other = body.clone();
                other[key] = value;
                assert_eq!(work(cli(&other)), ControlWork::Ordinary);
                assert_eq!(work(post(&other)), ControlWork::Ordinary);
            }
        }
    }

    #[test]
    fn attachment_stateful_requests_remain_on_the_ordered_connection_path() {
        let requests = [
            ControlRequest::Attach {
                session_id: "session".into(),
                owner_id: "owner".into(),
                seconds: 30,
                takeover: false,
                view_only: true,
                expected_binding: None,
                cmux_route_id: None,
                cmux_surface_route_id: None,
                cmux_binding_revision: None,
            },
            ControlRequest::AttachmentTranscript {
                after_epoch: None,
                after_sequence: 0,
                limit_bytes: 1024,
            },
            ControlRequest::AttachmentRenew { seconds: 30 },
            ControlRequest::AttachmentControlSync,
            ControlRequest::AttachmentSendInput {
                withheld_notice_ack: None,
                data_base64: "eA==".into(),
            },
            ControlRequest::AttachmentResize { rows: 24, cols: 80 },
            ControlRequest::AttachmentDetach {
                return_keyboard: false,
            },
        ];
        assert!(requests.iter().all(|request| {
            !blocking_control_request(request)
                && control_request_allowed(ClientKind::Attachment, request)
        }));
        let input = &requests[4];
        let legacy = serde_json::json!({"kind":"attachment_send_input", "data_base64":"eA=="});
        assert_eq!(serde_json::to_value(input).unwrap(), legacy);
        let mut invalid = legacy;
        invalid["withheld_notice_ack"] = serde_json::Value::Null;
        assert!(decode_control_request(&serde_json::to_vec(&invalid).unwrap()).is_err());
        let mut held = ControlResponse::failure(anyhow!("older refusal"));
        assert!(!held.input_held(input));
        held.result = serde_json::json!({"written":0, "extra":false});
        assert!(!held.input_held(input));
        held.result = serde_json::json!({"written":0});
        assert!(held.input_held(input));
        held.error = Some(" ".into());
        assert!(!held.input_held(input));
        held.error = Some(InputHeld.to_string());
        assert!(!held.input_held(&ControlRequest::AttachmentSendInput {
            data_base64: String::new(),
            withheld_notice_ack: None,
        }));
        let (root, _app, binding) = control_test_application();
        for request in [
            ControlRequest::CmuxAttachmentFailed {
                route_id: "route".into(),
                binding: binding.clone(),
            },
            ControlRequest::CmuxSessionSurfaceFailed {
                surface_route_id: "surface".into(),
                binding,
                binding_revision: 1,
            },
        ] {
            assert!(control_request_allowed(ClientKind::Attachment, &request));
        }
        for request in [
            ControlRequest::Status,
            ControlRequest::Stop { drain: false },
        ] {
            assert!(!control_request_allowed(ClientKind::Attachment, &request));
            assert!(!control_request_allowed(ClientKind::SharedReader, &request));
            assert!(control_request_allowed(ClientKind::HumanCli, &request));
        }
        assert!(blocking_control_request(&ControlRequest::Status));
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_peer_token_rejects_wrong_uid_invalid_pid_and_stale_generation() {
        let path = std::env::temp_dir().join(format!("aj-peer-{}", uuid::Uuid::new_v4().simple()));
        let listener = UnixListener::bind(&path).unwrap();
        let client = UnixStream::connect(&path).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        std::fs::remove_file(&path).unwrap();

        let token = AuditToken::from_stream(&server).unwrap();
        assert_eq!(token.same_user_pid().unwrap(), std::process::id());
        token.validate_live().unwrap();
        let mut wrong_user = token;
        wrong_user.values[1] ^= 1;
        assert!(wrong_user.same_user_pid().is_err());
        let mut invalid_pid = token;
        invalid_pid.values[5] = 0;
        assert!(invalid_pid.same_user_pid().is_err());
        let mut invalid_version = token;
        invalid_version.values[7] = 0;
        assert!(invalid_version.same_user_pid().is_err());
        let mut stale = token;
        stale.values[7] = if token.values[7] == 1 { 2 } else { 1 };
        assert_eq!(stale.same_user_pid().unwrap(), std::process::id());
        assert!(stale.validate_live().is_err());
        drop(client);
    }

    #[tokio::test]
    async fn cancelled_attachment_wait_retains_the_running_workers_permit() {
        let (root, app, _) = control_test_application();
        let capacity = app.blocking_operations.available_permits();
        let (started, running) = tokio::sync::oneshot::channel();
        let (release, finish) = std::sync::mpsc::channel();
        let task = tokio::spawn({
            let app = app.clone();
            async move {
                let mut connection = ConnectionState {
                    admission: None,
                    peer_identity: PeerProcessIdentity {
                        pid: std::process::id(),
                        native_start_marker: "test".into(),
                    },
                    attachment: None,
                };
                run_attachment_operation(
                    &app,
                    &mut connection,
                    ControlWork::Required,
                    move |_, _| {
                        started.send(()).unwrap();
                        finish
                            .recv_timeout(std::time::Duration::from_secs(5))
                            .unwrap();
                    },
                )
                .await
            }
        });
        running.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(app.blocking_operations.available_permits(), capacity - 1);
        release.send(()).unwrap();
        let all_permits = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            app.blocking_operations.acquire_many(capacity as u32),
        )
        .await
        .unwrap()
        .unwrap();
        drop(all_permits);
        let _ = std::fs::remove_dir_all(root);
    }

    fn open_persistent_surface(
        app: &Application,
        service_boot_id: &str,
        binding: &AttachmentBinding,
    ) -> crate::domain::CmuxSessionSurface {
        let (workspace, created) = app
            .store
            .reserve_cmux_task_workspace(service_boot_id, "task")
            .unwrap();
        assert!(created);
        let (reserved, created) = app
            .store
            .reserve_cmux_session_surface(service_boot_id, &workspace.id, binding)
            .unwrap();
        assert!(created);
        assert!(app
            .store
            .claim_cmux_task_workspace_create(&workspace.id, &reserved.id, service_boot_id)
            .unwrap());
        let opened = app
            .store
            .mark_cmux_workspace_and_initial_surface_open(
                &workspace.id,
                &reserved.id,
                service_boot_id,
                &uuid::Uuid::new_v4().to_string(),
                &uuid::Uuid::new_v4().to_string(),
            )
            .unwrap();
        app.store
            .mark_cmux_session_surface_connected(
                &opened.id,
                service_boot_id,
                binding,
                opened.binding_revision,
            )
            .unwrap()
    }

    #[test]
    fn persistent_attachment_sync_during_create_holds_until_surface_is_bound() -> Result<()> {
        let (root, app, mut binding) = control_test_application();
        app.store.lock()?.execute(
            r#"INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review,reserved_base)
               VALUES('task','work','base','{"copies":["setup"]}',1,'base')"#,
            [],
        )?;
        let sink = app
            .supervisor
            .attach_keyboard_fixture(&mut binding, std::io::sink(), None)?;
        let boot = app.service_boot_id();
        let (workspace, _) = app.store.reserve_cmux_task_workspace(boot, "task").unwrap();
        let (surface, _) = app
            .store
            .reserve_cmux_session_surface(boot, &workspace.id, &binding)
            .unwrap();
        assert!(app
            .store
            .claim_cmux_task_workspace_create(&workspace.id, &surface.id, boot)
            .unwrap());
        let connected = app
            .store
            .mark_cmux_session_surface_connected(
                &surface.id,
                boot,
                &binding,
                surface.binding_revision,
            )
            .unwrap();
        let mut connection = persistent_connection(binding.clone(), &connected, String::new());
        connection.attachment.as_mut().unwrap().lease = None;
        let (shutdown, _) = watch::channel(false);
        let send = |connection: &mut ConnectionState, request| {
            dispatch(request, &app, &shutdown, &serde_json::json!({}), connection)
        };
        let sync = send(&mut connection, ControlRequest::AttachmentControlSync)?;
        assert_eq!(sync.result["state"], "unknown_live");
        assert_eq!(sync.result["actual_input_state"], "view_only");
        assert!(connection.attachment.as_ref().unwrap().lease.is_none());
        let opened = app
            .store
            .mark_cmux_workspace_and_initial_surface_open(
                &workspace.id,
                &surface.id,
                boot,
                &uuid::Uuid::new_v4().to_string(),
                &uuid::Uuid::new_v4().to_string(),
            )
            .unwrap();
        assert_eq!(opened.attachment_state, "live");
        assert_eq!(
            persistent_sync_payload(&opened, "bound")["state"],
            "view_only"
        );
        let notice = |connection: &mut ConnectionState| -> Result<String> {
            let poll = ControlRequest::AttachmentTranscript {
                after_epoch: Some(binding.transcript_epoch.clone()),
                after_sequence: 0,
                limit_bytes: 65536,
            };
            Ok(send(connection, poll)?.result["withheld_notice_id"]
                .as_str()
                .context("missing private notice")?
                .to_owned())
        };
        let opening = notice(&mut connection)?;
        assert_eq!(notice(&mut connection)?, opening);
        assert!(
            !connection
                .attachment()?
                .output
                .permit
                .as_ref()
                .unwrap()
                .armed
        );
        let sync = send(&mut connection, ControlRequest::AttachmentControlSync)?;
        assert_eq!(sync.result["state"], "view_only");
        let current = notice(&mut connection)?;
        assert_ne!(current, opening);
        send(&mut connection, ControlRequest::AttachmentControlSync)?;
        assert_eq!(notice(&mut connection)?, current);
        assert!(connection.attachment()?.lease.is_none());
        drop(sink);
        std::fs::remove_dir(&app.paths.socket_dir)?;
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn structured_codex_terminal_keeps_output_and_release_but_refuses_input() -> Result<()> {
        let (root, app, binding) = control_test_application();
        let boot = app.service_boot_id();
        let session = &binding.session_id;
        let generation = &binding.role_generation_id;
        let process = serde_json::to_string(&binding.process)?;
        let surface = open_persistent_surface(&app, boot, &binding);
        let (surface, lease) = grant_persistent_controller(&app, boot, &binding, &surface);
        // Simulate an outstanding lease from an older service.
        app.store.lock()?.execute(
            "UPDATE sessions SET launch_config_json=json_set(launch_config_json,'$.argv',json_array('internal-codex-writer','--')) WHERE id=?1",
            params![session],
        )?;
        let state = crate::workflow::state(&app.store)?;
        assert_eq!(state.active_sessions[0]["terminal_input_supported"], false);
        app.store.verify_attachment_binding(&binding)?;
        let control = |action| {
            app.store.set_cmux_keyboard_control(
                &uuid::Uuid::new_v4().to_string(),
                boot,
                session,
                &surface.id,
                surface.binding_revision,
                surface.control_revision,
                action,
            )
        };
        let expiry = "2999-01-01T00:00:00Z";
        let store = &app.store;
        for error in [
            control(CmuxKeyboardControlAction::Acquire).unwrap_err(),
            store
                .verify_input_lease(session, &lease, &process, generation)
                .unwrap_err(),
            store
                .renew_input_lease(session, &lease, &process, generation, expiry)
                .unwrap_err(),
            store
                .takeover_input_lease(
                    session, "new", "other", &process, generation, expiry, "take",
                )
                .unwrap_err(),
        ] {
            assert!(error.to_string().contains("view only"), "{error}");
        }
        control(CmuxKeyboardControlAction::Release)?;
        store.release_input_lease(session, &lease)?;
        let error = store
            .acquire_input_lease(session, "new", "viewer", &process, generation, expiry)
            .unwrap_err();
        assert!(error.to_string().contains("view only"), "{error}");
        assert!(store.active_input_lease_owner(session)?.is_none());
        app.supervisor
            .install_synthetic_attachment_for_tests(binding.clone())?;
        let (shutdown, _) = watch::channel(false);
        let mut stale = persistent_connection(binding.clone(), &surface, lease);
        assert!(dispatch(
            ControlRequest::AttachmentControlSync,
            &app,
            &shutdown,
            &serde_json::json!({}),
            &mut stale,
        )
        .is_err());
        assert!(stale.attachment()?.lease.is_none());
        let reconciled = store.cmux_session_surface(&surface.id)?;
        assert_eq!(reconciled.actual_input_state, "view_only");
        assert!(reconciled.last_error.is_some());
        let mut viewer = ConnectionState {
            admission: None,
            peer_identity: PeerProcessIdentity::new(1, "viewer".into()).unwrap(),
            attachment: None,
        };
        let attached = dispatch(
            ControlRequest::Attach {
                session_id: session.clone(),
                owner_id: "viewer".into(),
                seconds: 30,
                takeover: false,
                view_only: false,
                expected_binding: None,
                cmux_route_id: None,
                cmux_surface_route_id: None,
                cmux_binding_revision: None,
            },
            &app,
            &shutdown,
            &serde_json::json!({}),
            &mut viewer,
        )?;
        assert_eq!(attached.result["mode"], "watch");
        assert_eq!(attached.result["control_available"], false);
        assert!(viewer.attachment()?.lease.is_none());
        std::fs::remove_dir(&app.paths.socket_dir)?;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn grant_persistent_controller(
        app: &Application,
        service_boot_id: &str,
        binding: &AttachmentBinding,
        surface: &crate::domain::CmuxSessionSurface,
    ) -> (crate::domain::CmuxSessionSurface, String) {
        let pending = app
            .store
            .set_cmux_keyboard_control(
                &uuid::Uuid::new_v4().to_string(),
                service_boot_id,
                &binding.session_id,
                &surface.id,
                surface.binding_revision,
                surface.control_revision,
                CmuxKeyboardControlAction::Acquire,
            )
            .unwrap();
        assert!(app
            .store
            .acknowledge_cmux_attachment_control(
                &surface.id,
                service_boot_id,
                binding,
                surface.binding_revision,
                pending.surface.control_revision,
                "control",
                None,
            )
            .unwrap());
        let lease = format!("persistent-control-{}", uuid::Uuid::new_v4());
        app.store
            .acquire_input_lease(
                &binding.session_id,
                &lease,
                "persistent-control-test-owner",
                &serde_json::to_string(&binding.process).unwrap(),
                &binding.role_generation_id,
                "2999-01-01T00:00:00Z",
            )
            .unwrap();
        (app.store.cmux_session_surface(&surface.id).unwrap(), lease)
    }

    fn persistent_connection(
        binding: AttachmentBinding,
        surface: &crate::domain::CmuxSessionSurface,
        lease: String,
    ) -> ConnectionState {
        ConnectionState {
            admission: None,
            peer_identity: PeerProcessIdentity::new(1, "persistent-control-peer".into()).unwrap(),
            attachment: Some(ConnectionAttachment {
                output: AttachmentOutput::default(),
                binding,
                owner_id: "persistent-control-test-owner".to_owned(),
                lease: Some(lease),
                cmux_route_id: None,
                cmux_surface_route_id: Some(surface.id.clone()),
                cmux_binding_revision: Some(surface.binding_revision),
            }),
        }
    }

    #[test]
    fn persistent_keyboard_rechecks_the_directive_at_lease_commit() -> Result<()> {
        use CmuxKeyboardControlAction::{Acquire, Release};

        fn request(
            store: &Store,
            surface: &crate::domain::CmuxSessionSurface,
            action: CmuxKeyboardControlAction,
        ) -> Result<crate::domain::CmuxSessionSurface> {
            Ok(store
                .set_cmux_keyboard_control(
                    &uuid::Uuid::new_v4().to_string(),
                    &surface.service_boot_id,
                    &surface.binding.session_id,
                    &surface.id,
                    surface.binding_revision,
                    surface.control_revision,
                    action,
                )?
                .surface)
        }

        for case in [
            "hold_acquire",
            "hold_release",
            "superseded",
            "post_commit",
            "newer_release",
            "explicit_failure",
            "missing",
            "renewal",
            "input",
            "resize",
            "detach",
            "disconnect",
            "released",
            "helper",
            "plain",
        ] {
            let (root, app, mut binding) = control_test_application();
            let output = root.join("keyboard-output");
            let finish = |app: Application| -> Result<()> {
                assert!(std::fs::read(&output)?.is_empty());
                std::fs::remove_dir(&app.paths.socket_dir)?;
                drop(app);
                std::fs::remove_dir_all(&root)?;
                Ok(())
            };
            let listed = case != "plain" && case != "superseded";
            app.supervisor.attach_keyboard_fixture(
                &mut binding,
                std::fs::File::create(&output)?,
                listed.then_some(true),
            )?;
            let boot = app.service_boot_id();
            let surface = open_persistent_surface(&app, boot, &binding);
            let mut connection = persistent_connection(binding.clone(), &surface, String::new());
            connection.attachment.as_mut().unwrap().lease = None;
            let (shutdown, _) = watch::channel(false);
            let sync = |connection: &mut ConnectionState| {
                dispatch(
                    ControlRequest::AttachmentControlSync,
                    &app,
                    &shutdown,
                    &serde_json::json!({}),
                    connection,
                )
            };
            let acquire = request(&app.store, &surface, Acquire)?;
            if case == "explicit_failure" {
                let detach = |connection: &mut ConnectionState| {
                    dispatch(
                        ControlRequest::AttachmentDetach {
                            return_keyboard: true,
                        },
                        &app,
                        &shutdown,
                        &serde_json::json!({}),
                        connection,
                    )
                };
                assert!(detach(&mut connection).is_err());
                let pending = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(pending.applied_revision, surface.applied_revision);
                assert_eq!(pending.control_revision, acquire.control_revision);
                assert!(pending.last_error.is_none());
                assert_eq!(sync(&mut connection)?.result["state"], "control");

                crate::supervisor::AFTER_KEYBOARD_RELEASE.set(Some(Box::new(|| {
                    bail!("fixture helper disconnected after release")
                })));
                assert!(detach(&mut connection).is_err());
                assert!(crate::supervisor::AFTER_KEYBOARD_RELEASE.take().is_none());
                assert!(connection.attachment()?.lease.is_none());
                let failed = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(failed.actual_input_state, "view_only");
                assert_eq!(failed.applied_revision, acquire.control_revision);
                assert_eq!(
                    failed.last_error.as_deref(),
                    Some("Keyboard handback could not be confirmed. Check Watch.")
                );
                connection.release_attachment(&app);
                let ended = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(ended.surface_state, "retired");
                assert_eq!(ended.attachment_state, "ended");
                assert_eq!(ended.last_error, failed.last_error);
                assert_eq!(
                    app.supervisor
                        .fixture_keyboard_returned(&binding.session_id),
                    Some(false)
                );
                finish(app)?;
                continue;
            }
            let taking = case == "hold_acquire";
            let pending = if taking {
                acquire
            } else {
                assert_eq!(sync(&mut connection)?.result["state"], "control");
                if matches!(case, "renewal" | "input" | "resize") {
                    let store = app.store.clone();
                    let before = store.active_input_lease_owner(&binding.session_id)?;
                    crate::store::AFTER_INPUT_INSPECTION.set(Some(Box::new(move || {
                        request(&store, &acquire, Release).unwrap();
                    })));
                    let result = dispatch(
                        late_persistent_request(case),
                        &app,
                        &shutdown,
                        &serde_json::json!({}),
                        &mut connection,
                    );
                    assert!(result
                        .err()
                        .unwrap()
                        .is::<crate::store::CmuxControlChanged>());
                    assert!(crate::store::AFTER_INPUT_INSPECTION.take().is_none());
                    assert_eq!(
                        before,
                        app.store.active_input_lease_owner(&binding.session_id)?
                    );
                    app.store.cmux_session_surface(&surface.id)?
                } else {
                    request(&app.store, &acquire, Release)?
                }
            };
            let prior = connection.attachment()?.lease.clone();
            if case == "missing" {
                app.store
                    .revoke_input_lease_for_session(&binding.session_id)?;
                connection.attachment.as_mut().unwrap().lease = None;
                assert!(sync(&mut connection).is_err());
                let failed = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(failed.actual_input_state, "view_only");
                assert!(failed.last_error.is_some());
                assert_eq!(
                    app.supervisor
                        .fixture_keyboard_returned(&binding.session_id),
                    Some(false)
                );
                request(&app.store, &failed, Acquire)?;
                assert_eq!(sync(&mut connection)?.result["state"], "control");
                assert!(connection.attachment()?.lease != prior);
                finish(app)?;
                continue;
            }
            if matches!(case, "renewal" | "input" | "resize") {
                assert!(pending.control_revision > pending.applied_revision);
                assert_eq!(connection.attachment()?.lease, prior);
                app.store
                    .verify_attachment_input(&binding, prior.as_deref().unwrap())?;
                let current = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(current.applied_revision, pending.applied_revision);
                assert_eq!(current.actual_input_state, "control");
                assert_eq!(persistent_sync_payload(&current, "")["state"], "view_only");
                assert_eq!(
                    app.supervisor
                        .fixture_keyboard_returned(&binding.session_id),
                    Some(false)
                );
            }
            if matches!(case, "detach" | "disconnect") {
                if case == "detach" {
                    dispatch(
                        ControlRequest::AttachmentDetach {
                            return_keyboard: false,
                        },
                        &app,
                        &shutdown,
                        &serde_json::json!({}),
                        &mut connection,
                    )?;
                } else {
                    connection.release_attachment(&app);
                }
                let ended = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(ended.attachment_state, "ended");
                assert_eq!(ended.applied_revision, pending.applied_revision);
                assert_eq!(ended.control_revision, pending.control_revision);
                assert!(app
                    .store
                    .active_input_lease_owner(&binding.session_id)?
                    .is_none());
                assert_eq!(
                    app.supervisor
                        .fixture_keyboard_returned(&binding.session_id),
                    Some(false)
                );
                finish(app)?;
                continue;
            }
            let store = app.store.clone();
            let target = pending.clone();
            crate::store::AFTER_INPUT_INSPECTION.set(Some(Box::new(move || match case {
                "hold_acquire" | "hold_release" => {
                    store
                        .mark_cmux_session_surface_observation_unknown(
                            &target.id,
                            &target.service_boot_id,
                            "uncertain observation",
                        )
                        .unwrap();
                }
                "superseded" | "post_commit" | "newer_release" => {
                    let action = if case == "newer_release" {
                        Release
                    } else {
                        Acquire
                    };
                    let supersede = move || request(&store, &target, action);
                    if case != "superseded" {
                        crate::supervisor::AFTER_KEYBOARD_RELEASE.set(Some(Box::new(move || {
                            supersede()?;
                            bail!("fixture helper disconnected after release")
                        })));
                    } else {
                        supersede().unwrap();
                    }
                }
                "released" => store
                    .revoke_input_lease_for_session(&target.binding.session_id)
                    .unwrap(),
                _ => (),
            })));
            let result = sync(&mut connection);
            assert!(crate::store::AFTER_INPUT_INSPECTION.take().is_none());
            let current = app.store.cmux_session_surface(&surface.id)?;
            let preserved = case.starts_with("hold") || case == "superseded";
            if matches!(case, "post_commit" | "newer_release") {
                assert!(result.is_err());
                assert!(connection.attachment()?.lease.is_none());
                assert_eq!(current.applied_revision, pending.control_revision);
                assert_eq!(current.control_revision, pending.control_revision + 1);
                assert_eq!(current.actual_input_state, "view_only");
                assert!(current.last_error.is_none());
                assert!(app
                    .store
                    .active_input_lease_owner(&binding.session_id)?
                    .is_none());
                let next = sync(&mut connection)?.result;
                assert_eq!(next["applied_revision"], current.control_revision);
                if case == "newer_release" {
                    assert_eq!(current.desired_input_state, "view_only");
                    assert_eq!(next["state"], "view_only");
                    assert!(connection.attachment()?.lease.is_none());
                } else {
                    assert_eq!(current.desired_input_state, "control");
                    assert_eq!(next["state"], "control");
                    assert!(connection.attachment()?.lease != prior);
                    app.store
                        .verify_attachment_input(&binding, connection.lease()?.1)?;
                }
            } else if preserved {
                if case.starts_with("hold") {
                    assert_eq!(result?.result["state"], "unknown_live");
                    assert_eq!(current.control_revision, pending.control_revision);
                    assert!(!app.store.acknowledge_cmux_attachment_control(
                        &surface.id,
                        boot,
                        &binding,
                        surface.binding_revision,
                        pending.control_revision,
                        "view_only",
                        None,
                    )?);
                    assert!(!app.store.reconcile_cmux_attachment_control(
                        &surface.id,
                        boot,
                        &binding,
                        surface.binding_revision,
                        pending.control_revision,
                        "view_only",
                        None,
                    )?);
                } else {
                    assert!(result.is_err());
                    assert_eq!(current.control_revision, pending.control_revision + 1);
                    assert_eq!(current.desired_input_state, "control");
                }
                assert_eq!(current.applied_revision, pending.applied_revision);
                assert_eq!(current.actual_input_state, pending.actual_input_state);
                if case == "superseded" {
                    let next = sync(&mut connection)?.result;
                    assert_eq!(next["state"], "control");
                    assert_eq!(next["applied_revision"], current.control_revision);
                }
                assert_eq!(connection.attachment()?.lease, prior);
                if let Some(token) = prior {
                    app.store.verify_attachment_input(&binding, &token)?;
                }
            } else {
                assert_eq!(result.is_err(), case == "released");
                assert_eq!(current.applied_revision, pending.control_revision);
                assert_eq!(current.actual_input_state, "view_only");
                assert!(connection.attachment()?.lease.is_none());
            }
            assert_eq!(
                app.store
                    .active_input_lease_owner(&binding.session_id)?
                    .is_some(),
                (preserved && !taking) || case == "post_commit"
            );
            assert_eq!(
                app.supervisor
                    .fixture_keyboard_returned(&binding.session_id),
                listed
                    .then_some(taking || matches!(case, "helper" | "renewal" | "input" | "resize"))
            );
            finish(app)?;
        }
        Ok(())
    }

    fn close_on_exec(fd: RawFd) -> bool {
        unsafe { libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC != 0 }
    }

    fn late_persistent_request(operation: &str) -> ControlRequest {
        match operation {
            "renewal" => ControlRequest::AttachmentRenew { seconds: 30 },
            "input" => ControlRequest::AttachmentSendInput {
                withheld_notice_ack: None,
                data_base64: "eA==".to_owned(),
            },
            "return" | "paste" => ControlRequest::AttachmentSendInput {
                withheld_notice_ack: None,
                data_base64: base64::engine::general_purpose::STANDARD.encode(
                    if operation == "return" {
                        "\r"
                    } else {
                        "\x1b[200~a\rb\x1b[201~"
                    },
                ),
            },
            "resize" => ControlRequest::AttachmentResize { rows: 24, cols: 80 },
            _ => unreachable!("unknown late persistent operation {operation}"),
        }
    }

    #[test]
    fn persistent_operations_recheck_surface_and_reconcile_late_failures() -> Result<()> {
        use std::io::Write;

        for (change, operation) in [
            ("unknown", "input"),
            ("unknown", "return"),
            ("unknown", "paste"),
            ("unknown", "renewal"),
            ("unknown", "resize"),
            ("workspace", "input"),
            ("workspace", "resize"),
            ("replacement", "input"),
            ("partial", "paste"),
            ("private", "return"),
            ("private_repair", "input"),
            ("missing_ack", "return"),
            ("stale_ack", "return"),
            ("other_view", "return"),
            ("replaced_gap", "input"),
            ("retiring_gap", "unchanged"),
            ("retiring_gap", "before_drain"),
            ("retiring_gap", "after_drain"),
            ("retiring_gap", "direct"),
            ("retiring_gap", "removed"),
            ("retiring_gap", "misplaced"),
            ("failed_reader", "return"),
            ("ignored_failure", "return"),
            ("valid", "input"),
        ] {
            let (root, app, mut binding) = control_test_application();
            let output = root.join("keyboard-output");
            let file = std::fs::File::create(&output)?;
            let finish = |app: Application| -> Result<()> {
                std::fs::remove_dir(&app.paths.socket_dir)?;
                drop(app);
                std::fs::remove_dir_all(&root)?;
                Ok(())
            };
            let private = matches!(
                change,
                "private"
                    | "private_repair"
                    | "missing_ack"
                    | "stale_ack"
                    | "other_view"
                    | "ignored_failure"
            );
            if private {
                app.store.lock()?.execute(
                    r#"INSERT INTO task_workspace_plans(task_id,branch,reviewed_base,review_json,explicit_review,reserved_base)
                       VALUES('task','work','base','{"copies":["setup"]}',1,'base')"#,
                    [],
                )?;
            }
            let sink = if change == "partial" {
                // The fixed buffer accepts one byte and then reports WriteZero.
                let sink = std::io::Cursor::new(vec![0u8; 1].into_boxed_slice());
                app.supervisor
                    .attach_keyboard_fixture(&mut binding, sink, Some(false))?
            } else {
                app.supervisor
                    .attach_keyboard_fixture(&mut binding, file, Some(false))?
            };
            let boot = app.service_boot_id();
            let surface = open_persistent_surface(&app, boot, &binding);
            let (surface, lease) = grant_persistent_controller(&app, boot, &binding, &surface);
            let mut connection = persistent_connection(binding.clone(), &surface, lease.clone());
            let receipts = || -> Result<i64> {
                Ok(app.store.lock()?.query_row(
                    "SELECT COUNT(*) FROM audit_events WHERE entity_id=?1
                     AND event_code IN ('first_use.keyboard_reserved','first_use.keyboard_submitted')",
                    [&binding.session_id],
                    |row| row.get(0),
                )?)
            };
            let assert_no_input = || -> Result<()> {
                assert!(std::fs::read(&output)?.is_empty(), "{change}/{operation}");
                assert_eq!(receipts()?, 0, "{change}/{operation}");
                Ok(())
            };
            let tear_tail = || -> Result<()> {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(sink.path()?)?
                    .write_all(b"{")?;
                Ok(())
            };
            let (shutdown, _) = watch::channel(false);
            let dispatch_to = |state: &mut ConnectionState, request| {
                dispatch(request, &app, &shutdown, &serde_json::json!({}), state)
            };
            let mut send = |request| dispatch_to(&mut connection, request);
            assert_eq!(
                send(ControlRequest::AttachmentControlSync)?.result["state"],
                "control"
            );
            let poll = |after_sequence, limit_bytes| ControlRequest::AttachmentTranscript {
                after_epoch: Some(binding.transcript_epoch.clone()),
                after_sequence,
                limit_bytes,
            };
            let replay = |after| -> Result<_> {
                let mut viewer = ConnectionState {
                    admission: None,
                    peer_identity: PeerProcessIdentity::new(1, "viewer".into()).unwrap(),
                    attachment: None,
                };
                let mut watch = |request| dispatch_to(&mut viewer, request);
                watch(ControlRequest::Attach {
                    session_id: binding.session_id.clone(),
                    owner_id: "other-view".into(),
                    seconds: 30,
                    takeover: false,
                    view_only: true,
                    expected_binding: Some(binding.clone()),
                    cmux_route_id: None,
                    cmux_surface_route_id: None,
                    cmux_binding_revision: None,
                })?;
                let first = watch(poll(0, 65536))?.result;
                let next = watch(poll(after, 65536))?.result;
                watch(ControlRequest::AttachmentDetach {
                    return_keyboard: false,
                })?;
                Ok((first, next))
            };
            if change == "private_repair" {
                tear_tail()?;
                assert!(send(poll(0, 65536)).is_err());
                assert!(send(late_persistent_request(operation)).is_err());
                assert_no_input()?;
                drop(sink);
                finish(app)?;
                continue;
            }
            let first = send(poll(0, 65536))?.result;
            assert_eq!(first["frames"], serde_json::json!([]));
            if private {
                let notice = |page: &serde_json::Value| {
                    page["withheld_notice_id"].as_str().map(str::to_owned)
                };
                let id = notice(&first).context("private notice")?;
                assert_eq!(send(poll(0, 65536))?.result, first);
                assert!(std::fs::read(sink.path()?)?.is_empty());
                send(late_persistent_request("resize"))?;
                let next = notice(&send(poll(0, 65536))?.result).context("resized notice")?;
                assert_ne!(next, id);
                let withheld_notice_ack = match change {
                    "missing_ack" => None,
                    "stale_ack" => Some(id),
                    "other_view" => {
                        let (viewer, retry) = replay(0)?;
                        assert_eq!(viewer, retry);
                        Some(notice(&viewer).context("viewer notice")?)
                    }
                    _ => Some(next),
                };
                if change == "ignored_failure" {
                    app.store.lock()?.execute_batch(
                        "CREATE TEMP TRIGGER ignore_failure BEFORE UPDATE OF capture_state ON sessions
                         WHEN NEW.capture_state='failed' BEGIN SELECT RAISE(IGNORE); END;",
                    )?;
                    app.supervisor.fail_keyboard_capture(&binding.session_id)?;
                    app.store.lock()?.query_row(
                        "SELECT 1 FROM sessions WHERE status='running' AND capture_state='capturing'",
                        [], |_| Ok(()),
                    )?;
                }
                let result = send(ControlRequest::AttachmentSendInput {
                    data_base64: "DQ==".into(),
                    withheld_notice_ack,
                });
                if change == "private" {
                    assert_eq!(result?.result["written"], 1);
                    assert_eq!(std::fs::read(&output)?, b"\r");
                    app.store.mark_cmux_session_surface_observation_unknown(
                        &surface.id,
                        boot,
                        "hold",
                    )?;
                    assert_eq!(
                        send(ControlRequest::AttachmentControlSync)?.result["state"],
                        "unknown_live"
                    );
                } else if change == "ignored_failure" {
                    assert!(!result?.ok);
                } else {
                    assert!(result.unwrap_err().to_string().contains("Private setup"));
                }
                if matches!(change, "private" | "ignored_failure") {
                    assert!(send(poll(0, 65536))?
                        .result
                        .get("withheld_notice_id")
                        .is_none());
                }
                if change != "private" {
                    assert_no_input()?;
                }
                drop(sink);
                finish(app)?;
                continue;
            }
            assert!(first.get("withheld_notice_id").is_none());
            if change == "valid" {
                let held = send(late_persistent_request("return"))?;
                assert!(held.input_held(&late_persistent_request("return")));
                assert!(!held.input_held(&late_persistent_request("resize")));
            }
            sink.append(b"prompt")?;
            assert_eq!(send(poll(0, 65536))?.result["next_sequence"], 1);
            if matches!(change, "replaced_gap" | "retiring_gap") {
                tear_tail()?;
                assert!(!send(late_persistent_request("input"))?.ok);
                let lost = send(poll(1, 65536))?.result;
                assert_eq!(lost["frames"][0]["gap"], true);
                if change == "retiring_gap" {
                    let path = sink.path()?;
                    let id = &binding.session_id;
                    let epoch = &binding.transcript_epoch;
                    // Keep the fixture reader attached while its stored binding drains.
                    let db = app.store.lock()?;
                    db.execute(
                        r#"UPDATE sessions SET status='exited',launch_state='finished',
                           exit_json='{"process_group_quiescent":true}' WHERE id=?1"#,
                        [id],
                    )?;
                    db.execute(
                        "UPDATE role_generations SET status='exited' WHERE id=?1",
                        [&binding.role_generation_id],
                    )?;
                    drop(db);
                    let staged = matches!(operation, "unchanged" | "after_drain");
                    if staged {
                        assert_eq!(send(poll(1, 65536))?.result, lost);
                    }
                    let advancing = matches!(operation, "removed" | "misplaced");
                    if advancing {
                        sink.append(b"next")?;
                    }
                    drop(sink);
                    if staged {
                        assert_eq!(send(poll(1, 65536))?.result, lost);
                    }
                    if operation != "before_drain" {
                        let process = serde_json::to_string(&binding.process)?;
                        assert!(app.store.mark_capture_complete(id, epoch, &process, None)?);
                    }
                    if operation == "unchanged" {
                        let scans = transcript::SCAN_COUNTS.get();
                        assert_eq!(send(poll(1, 65536))?.result, lost);
                        assert_eq!(transcript::SCAN_COUNTS.get(), scans);
                    } else {
                        let mut bytes = std::fs::read(&path)?;
                        if operation == "removed" {
                            crate::config::atomic_write(&path, &bytes)?;
                            let page = send(poll(1, 65536))?.result;
                            assert_eq!(page["frames"][0]["gap"], true);
                            assert_eq!(
                                page["frames"][0]["captured_at"],
                                lost["frames"][0]["captured_at"]
                            );
                            assert_eq!(page["frames"][1]["sequence"], 2);
                        }
                        if advancing {
                            // Retry from 1 even if the mixed reply was discarded.
                            let mut records = bytes.split_inclusive(|&byte| byte == b'\n');
                            let first = records.next().context("prompt")?;
                            let warning = records.next().context("warning")?;
                            let next = records.next().context("next")?;
                            let mut replacement = [first, next].concat();
                            if operation == "misplaced" {
                                replacement.extend_from_slice(warning);
                            }
                            bytes = replacement;
                        }
                        crate::config::atomic_write(&path, &bytes)?;
                        assert!(send(poll(1, 65536))
                            .unwrap_err()
                            .to_string()
                            .contains("changed after a gap"));
                        assert!(send(poll(1, 65536))
                            .unwrap_err()
                            .to_string()
                            .contains("Reconnect and replay from the start"));
                    }
                    assert_no_input()?;
                    finish(app)?;
                    continue;
                }
                // The new writer inherits exactly the same stored warning.
                let replacement = app.supervisor.attach_keyboard_fixture(
                    &mut binding.clone(),
                    std::fs::OpenOptions::new().append(true).open(&output)?,
                    Some(false),
                )?;
                assert!(send(poll(1, 65536))
                    .unwrap_err()
                    .to_string()
                    .contains("Terminal output changed"));
                let (first, repeated) = replay(1)?;
                assert_eq!(first["frames"][1]["gap"], true);
                assert_eq!(repeated, lost);
                assert!(std::fs::read(&output)?.is_empty());
                drop(sink);
                drop(replacement);
                finish(app)?;
                continue;
            }
            if change == "failed_reader" {
                sink.append(b"last")?;
                app.supervisor.fail_keyboard_capture(&binding.session_id)?;
                assert!(!send(late_persistent_request("return"))?.ok);
                let drain = send(poll(1, 65536))?.result;
                assert_eq!(drain["frames"][0]["sequence"], 2);
                assert!(!send(late_persistent_request("input"))?.ok);
                assert_no_input()?;
                drop(sink);
                finish(app)?;
                continue;
            }
            let mut after = 257;
            if change == "valid" {
                for _ in 2..=256 {
                    sink.append(b"x")?;
                }
                assert_eq!(send(poll(1, 1024))?.result["has_more"], true);
                assert!(!send(late_persistent_request("input"))?.ok);
                assert_eq!(send(poll(1, 65536))?.result["next_sequence"], 256);
                tear_tail()?;
                let lost = send(poll(256, 65536))?.result;
                assert_eq!(lost["frames"][0]["gap"], true);
                assert_eq!(lost["frames"][0]["sequence"], 256);
                assert_eq!(send(poll(256, 65536))?.result, lost);
                let held = send(late_persistent_request("return"))?;
                assert!(!held.ok && held.error.unwrap().contains("Nothing was sent"));
                assert_eq!(held.result, serde_json::json!({"written":0}));
                sink.append(b"next")?;
                let resumed = send(poll(256, 65536))?.result;
                assert_eq!(resumed["frames"][0]["gap"], true);
                assert_eq!(resumed["frames"][1]["sequence"], 257);
                assert!(!send(late_persistent_request("input"))?.ok);
                send(poll(257, 65536))?;
                send(late_persistent_request("resize"))?;
                assert!(!send(late_persistent_request("return"))?.ok);
                assert_eq!(
                    send(poll(257, 65536))?.result["frames"],
                    serde_json::json!([])
                );
                assert_no_input()?;
                app.store.verify_attachment_input(&binding, &lease)?;
                // Each block encodes to 256 KiB plus its header. Rotation retains
                // 23 blocks and appends one, leaving 15 more before the next cut.
                let block = vec![b'r'; 192 * 1024];
                for (blocks, discard) in [(39, false), (15, true)] {
                    for _ in 0..blocks {
                        sink.append(&block)?;
                        let page = send(poll(after, 256 * 1024))?;
                        after += 1;
                        assert_eq!(page.result["next_sequence"], after);
                    }
                    let discarded = if discard {
                        sink.append(b"first")?;
                        sink.append(&[b'x'; 1024])?;
                        tear_tail()?;
                        let page = send(poll(after, 65536))?.result;
                        assert_eq!(page["frames"][2]["gap"], true);
                        Some(page)
                    } else {
                        None
                    };
                    let before = sink.path()?.metadata()?.len();
                    let rotated = sink.append(&block)?.context("rotated frame")?;
                    assert!(sink.path()?.metadata()?.len() < before);
                    assert!(!send(late_persistent_request("input"))?.ok);
                    if let Some(page) = discarded {
                        let frames = page["frames"].as_array().unwrap();
                        for (limit, count) in [(1024, 1), (65536, 2)] {
                            let retry = send(poll(after, limit))?.result;
                            let selected = retry["frames"].as_array().unwrap();
                            assert_eq!(selected.as_slice(), &frames[..count]);
                            assert_eq!(retry["next_sequence"], after + count as u64);
                            assert_eq!(retry["has_more"], true);
                            assert!(!send(late_persistent_request("input"))?.ok);
                        }
                        after += 2;
                        let continued = send(poll(after, 256 * 1024))?.result;
                        assert_eq!(continued["frames"], serde_json::json!([frames[2], rotated]));
                        assert!(!send(late_persistent_request("input"))?.ok);
                    } else {
                        let page = send(poll(after, 256 * 1024))?.result;
                        assert_eq!(page["frames"], serde_json::json!([rotated]));
                        assert_eq!(send(poll(after, 256 * 1024))?.result, page);
                    }
                    after += 1;
                }
                send(poll(after, 65536))?;
                sink.append(b"ordinary echo")?;
            }
            let store = app.store.clone();
            let target = surface.clone();
            crate::store::AFTER_INPUT_INSPECTION.set(Some(Box::new(move || match change {
                "unknown" => {
                    store.mark_cmux_session_surface_observation_unknown(
                        &target.id, &target.service_boot_id, "fixture unknown",
                    ).unwrap();
                }
                "workspace" => {
                    store.lock().unwrap().execute(
                        "UPDATE tasks SET version=version+1 WHERE id='task'", [],
                    ).unwrap();
                }
                "replacement" => {
                    store.lock().unwrap().execute(
                        "UPDATE input_leases SET owner_id='other',lease_id_hash=?1 WHERE session_id=?2",
                        params![crate::auth::hash_secret("replacement"), target.binding.session_id],
                    ).unwrap();
                }
                _ => (),
            })));
            let result = send(late_persistent_request(operation));
            assert!(crate::store::AFTER_INPUT_INSPECTION.take().is_none());
            if change == "valid" {
                let written = result?;
                assert!(written.ok);
                assert_eq!(written.result, serde_json::json!({"written":1}));
                for operation in ["paste", "return", "renewal"] {
                    send(late_persistent_request(operation))?;
                }
                assert_eq!(std::fs::read(&output)?, b"x\x1b[200~a\rb\x1b[201~\r");
                app.store.verify_attachment_input(&binding, &lease)?;
                let path = sink.path()?;
                let copy = root.join("replacement");
                std::fs::copy(&path, &copy)?;
                std::fs::rename(copy, path)?;
                assert!(!send(late_persistent_request("input"))?.ok);
                assert!(send(poll(after, 65536))
                    .unwrap_err()
                    .to_string()
                    .contains("Terminal output changed"));
                assert_eq!(std::fs::read(&output)?, b"x\x1b[200~a\rb\x1b[201~\r");
            } else {
                let error = result.err().unwrap();
                assert_eq!(
                    error.is::<crate::store::CmuxControlChanged>(),
                    change == "unknown"
                );
                assert_eq!(
                    error.is::<crate::supervisor::TerminalEffectUncertain>(),
                    change == "partial"
                );
                if change == "replacement" {
                    app.store.verify_attachment_input(&binding, "replacement")?;
                    assert!(send(ControlRequest::AttachmentControlSync).is_err());
                }
                let current = app.store.cmux_session_surface(&surface.id)?;
                assert_eq!(current.actual_input_state, "view_only");
                if change == "unknown" {
                    assert_eq!(current.last_error.as_deref(), Some("fixture unknown"));
                }
                if operation == "renewal" {
                    let expiry: String = app.store.lock()?.query_row(
                        "SELECT expires_at FROM input_leases WHERE session_id=?1",
                        [&binding.session_id],
                        |row| row.get(0),
                    )?;
                    assert_eq!(expiry, "2999-01-01T00:00:00Z");
                }
                if operation == "return" {
                    assert_eq!(receipts()?, 0);
                }
                let sync = send(ControlRequest::AttachmentControlSync)?;
                assert_eq!(
                    sync.result["state"],
                    if change == "unknown" {
                        "unknown_live"
                    } else {
                        "view_only"
                    }
                );
                assert!(connection.attachment()?.lease.is_none());
                assert!(app.store.verify_attachment_input(&binding, &lease).is_err());
                assert!(std::fs::read(&output)?.is_empty());
                assert_eq!(
                    app.supervisor
                        .fixture_keyboard_returned(&binding.session_id),
                    Some(false)
                );
            }
            drop(sink);
            finish(app)?;
        }
        Ok(())
    }

    fn assert_late_persistent_cleanup(lifecycle: &str, operation: &str) {
        let (root, app, binding) = control_test_application();
        let service_boot_id = app.service_boot_id().to_owned();
        let surface = open_persistent_surface(&app, &service_boot_id, &binding);
        let (surface, lease) =
            grant_persistent_controller(&app, &service_boot_id, &binding, &surface);
        let surface = match lifecycle {
            "unknown" => app
                .store
                .mark_cmux_session_surface_observation_unknown(
                    &surface.id,
                    &service_boot_id,
                    "fixture malformed cmux observation",
                )
                .unwrap(),
            "lost" => {
                app.store
                    .mark_cmux_session_surface_lost(
                        &surface.id,
                        &service_boot_id,
                        surface.workspace_id.as_deref().unwrap(),
                        surface.surface_id.as_deref().unwrap(),
                    )
                    .unwrap();
                app.store.cmux_session_surface(&surface.id).unwrap()
            }
            _ => unreachable!("unknown persistent lifecycle {lifecycle}"),
        };
        let causal_error = surface.last_error.clone().expect("fixture causal error");
        let mut connection = persistent_connection(binding.clone(), &surface, lease.clone());
        assert_eq!(
            connection
                .attachment
                .as_ref()
                .and_then(|attachment| attachment.lease.as_deref()),
            Some(lease.as_str()),
            "{lifecycle}/{operation} must begin with a fresh connection secret"
        );
        assert_eq!(
            app.store
                .active_input_lease_owner(&binding.session_id)
                .unwrap()
                .as_ref()
                .map(|(owner, _)| owner.as_str()),
            Some("persistent-control-test-owner"),
            "{lifecycle}/{operation} must begin with durable input authority"
        );
        let (shutdown, _) = watch::channel(false);
        assert!(
            dispatch(
                late_persistent_request(operation),
                &app,
                &shutdown,
                &serde_json::json!({}),
                &mut connection,
            )
            .is_err(),
            "late {operation} unexpectedly retained {lifecycle}/live authority"
        );
        assert!(connection
            .attachment
            .as_ref()
            .and_then(|attachment| attachment.lease.as_deref())
            .is_none());
        assert_eq!(
            app.store
                .active_input_lease_owner(&binding.session_id)
                .unwrap(),
            None
        );
        let reconciled = app.store.cmux_session_surface(&surface.id).unwrap();
        assert_eq!(reconciled.surface_state, lifecycle);
        assert_eq!(reconciled.attachment_state, "live");
        assert_eq!(
            reconciled.actual_input_state,
            if lifecycle == "unknown" {
                "view_only"
            } else {
                "lost"
            }
        );
        assert_eq!(
            reconciled.last_error.as_deref().map(str::as_bytes),
            Some(causal_error.as_bytes()),
            "{lifecycle}/{operation} replaced the original causal error bytes"
        );
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn persistent_late_operations_clear_each_unknown_or_lost_live_authority() {
        for lifecycle in ["unknown", "lost"] {
            for operation in ["renewal", "input", "resize"] {
                assert_late_persistent_cleanup(lifecycle, operation);
            }
        }
    }

    #[test]
    fn persistent_retire_clears_the_secret_then_detach_records_the_exact_binding_ended() {
        let (root, app, binding) = control_test_application();
        let service_boot_id = app.service_boot_id().to_owned();
        let surface = open_persistent_surface(&app, &service_boot_id, &binding);
        let (surface, lease) =
            grant_persistent_controller(&app, &service_boot_id, &binding, &surface);
        app.store
            .mark_cmux_session_surface_lost(
                &surface.id,
                &service_boot_id,
                surface.workspace_id.as_deref().unwrap(),
                surface.surface_id.as_deref().unwrap(),
            )
            .unwrap();

        let mut connection = persistent_connection(binding.clone(), &surface, lease.clone());
        let (shutdown, _) = watch::channel(false);
        let retired = dispatch(
            ControlRequest::AttachmentControlSync,
            &app,
            &shutdown,
            &serde_json::json!({}),
            &mut connection,
        )
        .unwrap();
        assert_eq!(retired.result["state"], "retired");
        assert!(!serde_json::to_string(&retired).unwrap().contains(&lease));
        assert!(connection
            .attachment
            .as_ref()
            .and_then(|attachment| attachment.lease.as_deref())
            .is_none());
        assert_eq!(
            app.store
                .active_input_lease_owner(&binding.session_id)
                .unwrap(),
            None
        );
        assert_eq!(
            app.store
                .cmux_session_surface(&surface.id)
                .unwrap()
                .attachment_state,
            "live",
            "Retire clears secret first; only detach marks the exact connection ended"
        );

        let detached = dispatch(
            ControlRequest::AttachmentDetach {
                return_keyboard: false,
            },
            &app,
            &shutdown,
            &serde_json::json!({}),
            &mut connection,
        )
        .unwrap();
        assert_eq!(detached.result["detached"], true);
        assert_eq!(
            app.store
                .cmux_session_surface(&surface.id)
                .unwrap()
                .attachment_state,
            "ended"
        );

        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn shutdown_signal_accepts_only_an_already_requested_closed_channel() {
        let (shutdown, receiver) = watch::channel(false);
        signal_shutdown(&shutdown).unwrap();
        assert!(*receiver.borrow());

        let (shutdown, receiver) = watch::channel(false);
        shutdown.send(true).unwrap();
        drop(receiver);
        signal_shutdown(&shutdown).unwrap();

        let (shutdown, receiver) = watch::channel(false);
        drop(receiver);
        assert_eq!(
            signal_shutdown(&shutdown).unwrap_err().to_string(),
            "service shutdown channel is closed"
        );
        assert!(!*shutdown.borrow());
    }

    #[tokio::test]
    async fn listener_failure_drains_accepted_handlers_before_returning_error() {
        let (shutdown, mut stop) = watch::channel(false);
        let (completed, receipt) = tokio::sync::oneshot::channel();
        let mut connections = tokio::task::JoinSet::new();
        connections.spawn(async move {
            stop.wait_for(|stopping| *stopping).await.unwrap();
            tokio::task::yield_now().await;
            completed
                .send("reply and attachment cleanup completed")
                .unwrap();
        });
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            finish_control_connections(connections, &shutdown, Err(anyhow!("accept failed"))),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(error.to_string(), "accept failed");
        assert_eq!(
            receipt.await.unwrap(),
            "reply and attachment cleanup completed"
        );
    }

    #[tokio::test]
    async fn shutdown_waits_for_accepted_response_and_closes_idle_connections() {
        use futures_util::FutureExt;
        use std::time::{Duration, Instant};

        let (root, app, _) = control_test_application();
        let listener = bind(&app).unwrap();
        let (shutdown, _) = watch::channel(false);
        let padding = "x".repeat(2_500_000);
        let mut service = tokio::spawn(serve_bound(
            app.clone(),
            shutdown.clone(),
            serde_json::json!({"instance_id": "fixture", "padding": padding}),
            listener,
        ));
        let mut idle_before_hello = UnixStream::connect(&app.paths.control_socket)
            .await
            .unwrap();
        let mut idle_after_hello = ControlConnection::connect(&app.paths.control_socket)
            .await
            .unwrap();
        let workers = app.blocking_operations.try_acquire_many(16).unwrap();
        let state = app.desktop_state_overflow.try_acquire().unwrap();
        let mut queued = Vec::new();
        for _ in 0..16 {
            let mut waiter = Box::pin(ControlWork::Ordinary.acquire(&app));
            assert!(waiter.as_mut().now_or_never().is_none());
            queued.push(waiter);
        }
        assert_eq!(app.control_waiters.available_permits(), 0);
        assert!(matches!(
            app.permission_turn(true, || true).now_or_never(),
            Some(Ok(None))
        ));
        let mut client = tokio::time::timeout(
            Duration::from_secs(5),
            ControlConnection::connect(&app.paths.control_socket),
        )
        .await
        .unwrap()
        .unwrap();
        let cancel = ControlRequest::HumanCommand {
            command: HumanCommand::Control {
                operation_id: "cli-cancel".into(),
                task_id: "task".into(),
                expected_version: 1,
                action: "cancel".into(),
                payload: serde_json::json!({}),
            },
        };
        let start = Instant::now();
        let reply = tokio::time::timeout(Duration::from_secs(1), client.request(&cancel))
            .await
            .expect("CLI Cancel timed out under ordinary worker pressure")
            .unwrap()
            .result;
        assert!(start.elapsed() <= Duration::from_secs(1));
        assert_eq!(reply["operation_id"], "cli-cancel");
        assert_eq!(reply["entity_id"], "task");
        assert_eq!(reply["state"], "control_requested");
        assert_eq!(reply["version"], 2);
        drop((queued, state, workers));
        assert_eq!(app.control_waiters.available_permits(), 16);
        let first = app.task_stop_intent();
        let second = app.task_stop_intent();
        let mut approval = Box::pin(app.permission_turn(true, || true));
        assert!(approval.as_mut().now_or_never().is_none());
        drop(first);
        assert!(approval.as_mut().now_or_never().is_none());
        assert_eq!(app.blocking_operations.available_permits(), 16);
        drop(second);
        let claimed = tokio::time::timeout(Duration::from_secs(1), approval)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(app.control_waiters.available_permits(), 16);
        drop(claimed);
        let complete = client.request(&ControlRequest::Status).await.unwrap();
        assert!(serde_json::to_vec(&complete).unwrap().len() > MAX_CONTROL_REQUEST_BYTES);
        assert_eq!(complete.result["instance"]["padding"], padding);
        client
            .writer
            .as_mut()
            .unwrap()
            .write_all(b"{\"kind\":\"status\"}\n")
            .await
            .unwrap();
        let first_byte = client.reader.as_mut().unwrap().read_u8().await.unwrap();
        assert_eq!(first_byte, b'{');
        shutdown.send(true).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut service)
                .await
                .is_err(),
            "control listener abandoned a response that was still being written"
        );
        let mut remaining = Vec::new();
        client
            .reader
            .as_mut()
            .unwrap()
            .read_until(b'\n', &mut remaining)
            .await
            .unwrap();
        remaining.insert(0, first_byte);
        let response: ControlResponse = serde_json::from_slice(&remaining).unwrap();
        assert!(response.ok);
        assert_eq!(response.result["instance"]["padding"], padding);
        tokio::time::timeout(std::time::Duration::from_secs(2), service)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let before_hello_error = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            idle_before_hello.read_u8(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(before_hello_error.kind(), std::io::ErrorKind::UnexpectedEof);
        let after_hello_error = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            idle_after_hello.reader.as_mut().unwrap().read_u8(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(after_hello_error.kind(), std::io::ErrorKind::UnexpectedEof);
        drop((client, idle_before_hello, idle_after_hello, app));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn oversized_control_requests_do_not_reach_business_dispatch() {
        let (root, app, _) = control_test_application();
        app.store
            .lock()
            .unwrap()
            .execute("UPDATE projects SET queue_paused=0 WHERE id='project'", [])
            .unwrap();
        let listener = bind(&app).unwrap();
        let (shutdown, _) = watch::channel(false);
        let service = tokio::spawn(serve_bound(
            app.clone(),
            shutdown.clone(),
            serde_json::json!({"instance_id":"fixture"}),
            listener,
        ));
        let small = ControlRequest::HumanCommand {
            command: HumanCommand::SetQueuePaused {
                operation_id: "bounded-pause".into(),
                project_id: "project".into(),
                expected_version: 1,
                paused: true,
            },
        };
        let mut frame = serde_json::to_value(&small).unwrap();
        frame["padding"] = serde_json::json!("x".repeat(MAX_CONTROL_REQUEST_BYTES));
        let mut frame = serde_json::to_vec(&frame).unwrap();
        assert!(serde_json::from_slice::<ControlRequest>(&frame).is_ok());
        frame.push(b'\n');
        let mut raw = ControlConnection::connect(&app.paths.control_socket)
            .await
            .unwrap();
        let written = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            raw.writer.as_mut().unwrap().write_all(&frame),
        )
        .await
        .unwrap();
        if let Err(error) = written {
            assert!(matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
            ));
        }
        let closed = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            raw.reader.as_mut().unwrap().read_u8(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(matches!(
            closed.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
        ));
        let state: (bool, i64) = app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT queue_paused,version FROM projects WHERE id='project'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, (false, 1));
        let mut valid = ControlConnection::connect(&app.paths.control_socket)
            .await
            .unwrap();
        valid.request(&small).await.unwrap();
        let paused: bool = app
            .store
            .lock()
            .unwrap()
            .query_row(
                "SELECT queue_paused FROM projects WHERE id='project'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            paused,
            "the same bounded command must actually mutate the fixture"
        );
        shutdown.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), service)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop((raw, valid, app));
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn response_bound_preserves_exact_frames_and_poisons_oversized_reads() {
        // This is a deadlock guard for three maximum-size frames in a debug
        // build. Each individual write still enforces the production deadline.
        tokio::time::timeout(CONTROL_WRITE_DEADLINE * 3, async {
            let (server, client) = UnixStream::pair().unwrap();
            let (server_reader, mut server_writer) = server.into_split();
            let (client_reader, client_writer) = client.into_split();
            let mut client = ControlConnection {
                instance_id: "fixture".into(),
                reader: Some(BufReader::new(client_reader)),
                writer: Some(client_writer),
            };
            let mut response = ControlResponse::success(serde_json::json!({"padding":""})).unwrap();
            let overhead = serde_json::to_vec(&response).unwrap().len();
            let payload_bytes = MAX_CONTROL_RESPONSE_BYTES - overhead;
            response.result["padding"] = serde_json::json!("x".repeat(payload_bytes));
            let server = tokio::spawn(async move {
                let mut reader = BufReader::new(server_reader);
                read_control_message(&mut reader, MAX_CONTROL_REQUEST_BYTES, "control request")
                    .await
                    .unwrap()
                    .unwrap();
                write_control_response(&mut server_writer, &response)
                    .await
                    .unwrap();
                response.result["padding"] = serde_json::json!("x".repeat(payload_bytes + 1));
                read_control_message(&mut reader, MAX_CONTROL_REQUEST_BYTES, "control request")
                    .await
                    .unwrap()
                    .unwrap();
                write_control_response(&mut server_writer, &response)
                    .await
                    .unwrap();
                read_control_message(&mut reader, MAX_CONTROL_REQUEST_BYTES, "control request")
                    .await
                    .unwrap()
                    .unwrap();
                let mut encoded = serde_json::to_vec(&response).unwrap();
                encoded.push(b'\n');
                if let Err(error) = server_writer.write_all(&encoded).await {
                    assert!(matches!(
                        error.kind(),
                        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                    ));
                }
            });
            let exact = client.request(&ControlRequest::Status).await.unwrap();
            assert_eq!(
                exact.result["padding"].as_str().unwrap().len(),
                payload_bytes
            );
            assert!(!client.is_poisoned());
            let bounded = client
                .request(&ControlRequest::Status)
                .await
                .unwrap_err()
                .to_string();
            assert!(bounded.contains("control response exceeds the 16 MiB message limit"));
            assert!(
                !client.is_poisoned(),
                "a complete bounded failure is still a valid frame"
            );
            let corrupt = client
                .request(&ControlRequest::Status)
                .await
                .unwrap_err()
                .to_string();
            assert!(corrupt.contains(&format!(
                "control response exceeds the {} byte message limit",
                MAX_CONTROL_RESPONSE_BYTES
            )));
            assert!(client.is_poisoned());
            assert!(client
                .request(&ControlRequest::Status)
                .await
                .unwrap_err()
                .to_string()
                .contains("unavailable after a request failure"));
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn control_socket_client_listener_and_accepted_descriptors_are_close_on_exec() {
        let (root, app, _) = control_test_application();
        let listener = bind(&app).unwrap();
        assert!(close_on_exec(listener.as_raw_fd()));
        let accepted = async {
            let mut accepted = accept_control_stream(&listener).await.unwrap();
            let accepted_close_on_exec = close_on_exec(accepted.as_raw_fd());
            let mut frame = Vec::new();
            BufReader::new(&mut accepted)
                .read_until(b'\n', &mut frame)
                .await
                .unwrap();
            assert!(serde_json::from_slice::<Hello>(&frame).is_ok());
            let response = serde_json::json!({"ok":true,"descriptor":protocol::Descriptor::new("fixture".into(), ClientKind::HumanCli)});
            let mut encoded = serde_json::to_vec(&response).unwrap();
            encoded.push(b'\n');
            accepted.write_all(&encoded).await.unwrap();
            accepted_close_on_exec
        };
        let (client, accepted_close_on_exec) = tokio::join!(
            ControlConnection::connect(&app.paths.control_socket),
            accepted
        );
        let client = client.unwrap();
        assert_eq!(client.instance_id(), "fixture");
        assert!(close_on_exec(
            client.writer.as_ref().unwrap().as_ref().as_raw_fd()
        ));
        assert!(accepted_close_on_exec);
        drop(client);
        drop(listener);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn hello_refuses_business_first_and_duplicate_without_dispatch() {
        let (root, app, _) = control_test_application();
        let (shutdown, _) = watch::channel(false);
        for (first, reason) in [
            (br#"{"kind":"status"}"#.as_slice(), "missing"),
            (br#"{"kind":"hello","generation":1,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":2,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":3,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":4,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":5,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":7,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":6,"client_kind":"human_cli","required_features":["native_desktop_v1","conversation_v1"]}"#.as_slice(), "missing_required_feature"),
            (br#"{"kind":"hello","generation":0,"client_kind":"human_cli","required_features":[]}"#.as_slice(), "incompatible_generation"),
            (br#"{"kind":"hello","generation":6,"client_kind":"browser","required_features":[]}"#.as_slice(), "wrong_client_kind"),
            (br#"{"kind":"hello","generation":6,"client_kind":"human_cli","required_features":["native_provider_supported"]}"#.as_slice(), "missing_required_feature"),
            (br#"{"kind":"hello","generation":6,"client_kind":"human_cli","required_features":[],"extra":true}"#.as_slice(), "malformed"),
        ] {
            let (server, client) = UnixStream::pair().unwrap();
            let app = app.clone();
            let shutdown = shutdown.clone();
            let task = tokio::spawn(async move {
                serve_connection(
                    server, app, shutdown, serde_json::json!({"instance_id":"fixture"}),
                    ConnectionState {
                        admission: None,
                        peer_identity: PeerProcessIdentity::new(1, "fixture".into()).unwrap(),
                        attachment: None,
                    },
                    watch::channel(AtomicBool::new(false)).1,
                    std::time::Duration::from_secs(1),
                ).await
            });
            let (client_reader, mut client_writer) = client.into_split();
            let mut client_reader = BufReader::new(client_reader);
            client_writer.write_all(first).await.unwrap();
            client_writer.write_all(b"\n").await.unwrap();
            let mut response = Vec::new();
            client_reader.read_until(b'\n', &mut response).await.unwrap();
            let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
            assert_eq!(response["protocol_error"]["reason"], reason);
            assert_eq!(client_reader.read_u8().await.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
            task.await.unwrap().unwrap();
        }

        let (server, client) = UnixStream::pair().unwrap();
        let server_app = app.clone();
        let task = tokio::spawn(async move {
            serve_connection(
                server,
                server_app,
                shutdown,
                serde_json::json!({"instance_id":"fixture"}),
                ConnectionState {
                    admission: None,
                    peer_identity: PeerProcessIdentity::new(1, "fixture".into()).unwrap(),
                    attachment: None,
                },
                watch::channel(AtomicBool::new(false)).1,
                std::time::Duration::from_secs(1),
            )
            .await
        });
        let (client_reader, mut client_writer) = client.into_split();
        let mut client_reader = BufReader::new(client_reader);
        let hello = b"{\"kind\":\"hello\",\"generation\":6,\"client_kind\":\"human_cli\",\"required_features\":[\"control_requests_v1\"]}\n";
        client_writer.write_all(hello).await.unwrap();
        let mut response = Vec::new();
        client_reader
            .read_until(b'\n', &mut response)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&response).unwrap()["ok"],
            true
        );
        client_writer
            .write_all(b"{\"kind\":\"status\"}\n")
            .await
            .unwrap();
        response.clear();
        client_reader
            .read_until(b'\n', &mut response)
            .await
            .unwrap();
        assert!(
            serde_json::from_slice::<ControlResponse>(&response)
                .unwrap()
                .ok
        );
        client_writer.write_all(hello).await.unwrap();
        response.clear();
        client_reader
            .read_until(b'\n', &mut response)
            .await
            .unwrap();
        assert!(
            !serde_json::from_slice::<ControlResponse>(&response)
                .unwrap()
                .ok
        );
        assert_eq!(
            client_reader.read_u8().await.unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        task.await.unwrap().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn closed_older_server_does_not_receive_a_business_request() {
        let (root, app, _) = control_test_application();
        let listener = bind(&app).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut first = Vec::new();
            reader.read_until(b'\n', &mut first).await.unwrap();
            assert!(serde_json::from_slice::<Hello>(&first).is_ok());
            let mut second = Vec::new();
            assert!(tokio::time::timeout(
                std::time::Duration::from_millis(50),
                reader.read_until(b'\n', &mut second),
            )
            .await
            .is_err());
        });
        let error = ControlConnection::connect(&app.paths.control_socket)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("may be older or may have closed"));
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn g14_idle_connection_releases_exact_lease_and_route_after_healthy_polling() {
        let (root, app, binding) = control_test_application();
        let service_boot_id = app.service_boot_id().to_owned();
        let (route, created) = app
            .store
            .reserve_cmux_attachment_route(&service_boot_id, &binding, CmuxAttachmentMode::Control)
            .unwrap();
        assert!(created);
        app.store
            .mark_cmux_surface_open(
                &route.id,
                &service_boot_id,
                &uuid::Uuid::new_v4().to_string(),
                &uuid::Uuid::new_v4().to_string(),
            )
            .unwrap();
        app.store
            .mark_cmux_attachment_connected(
                &route.id,
                &service_boot_id,
                &binding,
                CmuxAttachmentMode::Control,
            )
            .unwrap();
        let lease = "g14-idle-lease".to_owned();
        app.store
            .acquire_input_lease(
                &binding.session_id,
                &lease,
                "g14-human",
                &serde_json::to_string(&binding.process).unwrap(),
                &binding.role_generation_id,
                "2999-01-01T00:00:00Z",
            )
            .unwrap();

        let (server, client) = UnixStream::pair().unwrap();
        let (shutdown, _) = watch::channel(false);
        let server_app = app.clone();
        let server_binding = binding.clone();
        let server_lease = lease.clone();
        let server_route_id = route.id.clone();
        let server_task = tokio::spawn(async move {
            serve_connection(
                server,
                server_app,
                shutdown,
                serde_json::json!({}),
                ConnectionState {
                    admission: None,
                    peer_identity: PeerProcessIdentity::new(1, "g14-peer".into()).unwrap(),
                    attachment: Some(ConnectionAttachment {
                        output: AttachmentOutput::default(),
                        binding: server_binding,
                        owner_id: "g14-human".to_owned(),
                        lease: Some(server_lease),
                        cmux_route_id: Some(server_route_id),
                        cmux_surface_route_id: None,
                        cmux_binding_revision: None,
                    }),
                },
                watch::channel(AtomicBool::new(true)).1,
                std::time::Duration::from_millis(100),
            )
            .await
        });
        let (client_reader, mut client_writer) = client.into_split();
        let mut client_reader = BufReader::new(client_reader);
        client_writer.write_all(b"{\"kind\":\"hello\",\"generation\":6,\"client_kind\":\"attachment\",\"required_features\":[\"attachment_v1\"]}\n").await.unwrap();
        let mut descriptor = Vec::new();
        client_reader
            .read_until(b'\n', &mut descriptor)
            .await
            .unwrap();
        let hello: serde_json::Value = serde_json::from_slice(&descriptor).unwrap();
        assert_eq!(hello["ok"], true);
        assert_eq!(hello["instance_key"], app.paths.root_key());
        assert_eq!(hello["incarnation"], app.service_boot_id());
        for _ in 0..3 {
            client_writer
                .write_all(b"{\"kind\":\"stop\",\"drain\":false}\n")
                .await
                .unwrap();
            let mut response = Vec::new();
            client_reader
                .read_until(b'\n', &mut response)
                .await
                .unwrap();
            let response: serde_json::Value = serde_json::from_slice(&response).unwrap();
            assert_eq!(response["ok"], false);
            assert_eq!(
                response["error"],
                "Attachment clients may only use attachment requests"
            );
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert_eq!(
            app.store
                .active_input_lease_owner(&binding.session_id)
                .unwrap()
                .as_ref()
                .map(|(owner, _)| owner.as_str()),
            Some("g14-human"),
        );
        assert_eq!(
            app.store
                .cmux_attachment_route(&route.id)
                .unwrap()
                .attachment_state,
            "live"
        );

        // Fragments keep making progress without completing a new request.
        let idle = tokio::time::timeout(std::time::Duration::from_millis(400), async {
            let mut server_task = server_task;
            let mut fragments = tokio::time::interval(std::time::Duration::from_millis(20));
            loop {
                tokio::select! {
                    result = &mut server_task => break result,
                    _ = fragments.tick() => {
                        if client_writer.write_all(b" ").await.is_err() {
                            break server_task.await;
                        }
                    }
                }
            }
        })
        .await
        .expect("injected idle deadline did not end the control connection")
        .unwrap()
        .unwrap_err()
        .to_string();
        assert!(idle.contains("idle read deadline expired"));
        assert_eq!(
            app.store
                .active_input_lease_owner(&binding.session_id)
                .unwrap(),
            None
        );
        assert_eq!(
            app.store
                .cmux_attachment_route(&route.id)
                .unwrap()
                .attachment_state,
            "ended"
        );
        drop(client_writer);
        drop(app);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn desktop_pairing_revalidates_queued_peer_and_exact_cmux_generation() {
        let peer = PeerProcessIdentity::new(4242, "Thu Sep 18 12:00:00 2026".into()).unwrap();
        let current = Cell::new(true);
        let captures = Cell::new(0);
        let capture = || {
            admit_human_control(
                peer.clone(),
                |_| Ok(false),
                || {
                    if current.get() {
                        Ok(())
                    } else {
                        Err(anyhow!("retained audit token is stale"))
                    }
                },
                |_| {
                    captures.set(captures.get() + 1);
                    Ok(())
                },
            )
        };
        capture().unwrap();
        current.set(false); // Same PID and coarse start after queued dispatch.
        assert!(format!("{:#}", capture().unwrap_err()).contains("audit token is stale"));
        assert_eq!(captures.get(), 1);
        current.set(true);
        assert!(admit_human_control(peer, |_| Ok(true), || Ok(()), |_| Ok(())).is_err());
        crate::supervisor::assert_paired_cmux_generation_contract();
    }

    #[tokio::test]
    async fn shared_read_deadlines_are_fixed_and_late_frames_stay_private() -> Result<()> {
        use super::application_reads::{release_frame, Released};
        use crate::operations::application_reads::{
            Access, Audience, ReadQuery, ReadRefusal, ReadState, Registry,
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::Duration;

        const CLOCK_FAILED: u64 = u64::MAX;
        let (root, app, _) = tokio::task::spawn_blocking(control_test_application).await?;
        let elapsed = Arc::new(AtomicU64::new(0));
        let source = Arc::clone(&elapsed);
        let requests = Arc::new(Registry::<()>::with_clock(Box::new(move || {
            let seconds = source.load(Ordering::SeqCst);
            (seconds != CLOCK_FAILED).then(|| Duration::from_secs(seconds))
        })));
        let access = Access {
            tasks: true,
            search: false,
            export: false,
        };
        let at = |seconds| elapsed.store(seconds, Ordering::SeqCst);
        let state = |id: &str, seconds| {
            at(seconds);
            requests.status(id).map(|s| s.state)
        };
        let propose = |id: &str| -> Result<_> {
            let (review, handoff) =
                requests.propose(&app.store, id, "project".into(), 1, access)?;
            let token = review["request"]["shared"]["review"]
                .as_str()
                .context("review")?;
            Ok((token.to_owned(), handoff))
        };
        let waiting = requests.open(access, Arc::new(()))?;
        assert_eq!(state(waiting.id(), 299)?, ReadState::Pending);
        assert_eq!(state(waiting.id(), 300)?, ReadState::Expired);

        let undecided = requests.open(access, Arc::new(()))?;
        let (review, mac_view) = propose(undecided.id())?;
        let (server, mut client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        writer.writable().await?;
        let after_sleep = 30_000;
        at(after_sleep);
        let late = release_frame(&mut writer, b"review", &mac_view, || Ok(())).await?;
        assert_eq!(late, Released::Refused(ReadRefusal::Ended));
        drop(writer);
        let mut received = Vec::new();
        client.read_to_end(&mut received).await?;
        assert!(received.is_empty());
        let approval = requests.allow(undecided.id(), &review);
        assert_eq!(approval, Err(ReadRefusal::Ended));
        assert_eq!(state(undecided.id(), after_sleep)?, ReadState::Expired);

        let list: ReadQuery =
            serde_json::from_value(serde_json::json!({"operation":"list","category":"tasks"}))?;
        for (ending, refusal, opened) in [
            ("stopped", ReadRefusal::Ended, 40_000),
            ("expired", ReadRefusal::Ended, 50_000),
            ("changed", ReadRefusal::Changed, 60_000),
        ] {
            at(opened);
            let reader = requests.open(access, Arc::new(()))?;
            let id = reader.id().to_owned();
            let read = || requests.read(&app.store, &id, Audience::Reader, &list);
            let (review, _) = propose(&id)?;
            assert_eq!(read().err(), Some(ReadRefusal::Pending));
            at(opened + 60);
            requests.allow(&id, &review)?;
            assert_eq!(state(&id, opened + 659)?, ReadState::Allowed);
            let (answer, handoff) = read()?;
            let frame = serde_json::to_vec(&answer)?;
            let (server, mut client) = UnixStream::pair()?;
            let (_, mut writer) = server.into_split();
            writer.writable().await?;
            assert_eq!(handoff.recheck(&app.store), Ok(()));
            let sent = release_frame(&mut writer, &frame, &handoff, || Ok(())).await?;
            assert_eq!(sent, Released::Sent);
            match ending {
                "stopped" => {
                    requests.stop(&id)?;
                    requests.stop(&id)?;
                }
                "expired" => {
                    at(opened + 660);
                    assert_eq!(handoff.publish(|| ()), Err(refusal));
                }
                _ => {
                    app.store.lock()?.execute(
                        "UPDATE tasks SET title='Renamed',version=version+1 WHERE id='task'",
                        [],
                    )?;
                }
            }
            assert_eq!(handoff.recheck(&app.store), Err(refusal));
            let late = release_frame(&mut writer, &frame, &handoff, || Ok(())).await?;
            assert_eq!(late, Released::Refused(refusal));
            drop(writer);
            let mut received = Vec::new();
            client.read_to_end(&mut received).await?;
            assert_eq!(received, frame);
            drop(reader);
            assert_eq!(state(&id, opened + 660), Err(ReadRefusal::Ended));
        }

        let now = 70_000;
        at(now);
        let reader = requests.open(access, Arc::new(()))?;
        let (review, _) = propose(reader.id())?;
        at(CLOCK_FAILED);
        let approval = requests.allow(reader.id(), &review);
        assert_eq!(approval, Err(ReadRefusal::Unavailable));
        at(now);
        requests.allow(reader.id(), &review)?;
        let (_, handoff) = requests.read(&app.store, reader.id(), Audience::Reader, &list)?;
        for unusable in [CLOCK_FAILED, now - 1] {
            assert_eq!(state(reader.id(), unusable), Err(ReadRefusal::Unavailable));
            assert_eq!(handoff.publish(|| ()), Err(ReadRefusal::Unavailable));
        }
        requests.stop(reader.id())?;
        assert_eq!(state(reader.id(), now)?, ReadState::Stopped);
        at(CLOCK_FAILED - 1);
        let overflow = requests.open(access, Arc::new(())).err();
        assert_eq!(overflow, Some(ReadRefusal::Unavailable));
        tokio::fs::remove_dir(&app.paths.socket_dir).await?;
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[test]
    fn control_admission_rejects_a_post_inventory_same_pid_start_replacement_before_dispatch() {
        let peer = PeerProcessIdentity::new(4242, "Thu Sep 18 12:00:00 2026".into()).unwrap();
        let same_pid_start_replacement =
            PeerProcessIdentity::new(4242, "Thu Sep 18 12:00:00 2026".into()).unwrap();
        let inventory_calls = Cell::new(0);
        let kernel_generation_is_current = Cell::new(true);
        let dispatches = Cell::new(0);

        let error = admit_human_control(
            peer.clone(),
            |observed| {
                inventory_calls.set(inventory_calls.get() + 1);
                assert_eq!(observed, &same_pid_start_replacement);
                // The replacement has the same PID and coarse lstart marker,
                // but the retained audit-token generation is no longer live.
                kernel_generation_is_current.set(false);
                Ok(false)
            },
            || {
                if kernel_generation_is_current.get() {
                    Ok(())
                } else {
                    Err(anyhow!("original audit-token generation is no longer live"))
                }
            },
            |_| {
                dispatches.set(dispatches.get() + 1);
                Ok(())
            },
        )
        .unwrap_err();

        assert_eq!(inventory_calls.get(), 1);
        assert_eq!(dispatches.get(), 0);
        assert!(format!("{error:#}").contains("original audit-token generation is no longer live"));
    }

    #[test]
    fn control_admission_dispatches_once_when_the_original_generation_is_current() {
        let peer = PeerProcessIdentity::new(4242, "Thu Sep 18 12:00:00 2026".into()).unwrap();
        let inventory_calls = Cell::new(0);
        let dispatches = Cell::new(0);

        let admitted = admit_human_control(
            peer.clone(),
            |observed| {
                inventory_calls.set(inventory_calls.get() + 1);
                assert_eq!(observed, &peer);
                Ok(false)
            },
            || Ok(()),
            |identity| {
                dispatches.set(dispatches.get() + 1);
                Ok(identity)
            },
        )
        .unwrap();

        assert_eq!(admitted, peer);
        assert_eq!(inventory_calls.get(), 1);
        assert_eq!(dispatches.get(), 1);
    }
}
