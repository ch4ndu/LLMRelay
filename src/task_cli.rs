use crate::domain::{ExecutionContext, HookEnvelope, RolePeerProvenance, RoleResultReport};
use crate::operations::Application;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{watch, Semaphore};

const MAX_FIRST_FRAME_CONNECTIONS: usize = 64;
const FIRST_FRAME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleRequest {
    pub credential: String,
    #[serde(flatten)]
    pub operation: RoleOperation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoleOperation {
    Context,
    /// Inspect only the role bound to the live credential and process. This
    /// lets an MCP client connect before a person submits the first task prompt.
    ContextRole,
    /// Private MCP transport observation. This never submits a prompt or changes workflow state.
    McpToolsListed,
    /// Private bridge operations. A cancelled wait never claims a notice.
    WaitForManagerNotice,
    ClaimManagerNotice,
    AgyToolsListed {
        names: Vec<String>,
    },
    AgyHook {
        payload: serde_json::Value,
    },
    McpTool {
        name: String,
        arguments: serde_json::Value,
    },
    ContextIndex,
    ContextPage {
        cursor: String,
    },
    Report {
        report: RoleResultReport,
    },
    Hook {
        envelope: HookEnvelope,
    },
    PermissionRequest {
        envelope: HookEnvelope,
    },
    ProposeTransition {
        operation_id: String,
        phase: String,
        evidence: Vec<String>,
    },
    AcknowledgeGuidance {
        guidance_id: String,
    },
    SetupRead {
        relative_path: String,
    },
    RecordExplorerDecision {
        input: serde_json::Value,
    },
    ConfigureLanes {
        input: serde_json::Value,
    },
    RequestIntegration {
        input: serde_json::Value,
    },
    YieldLane {
        input: serde_json::Value,
    },
    SelectChecks {
        input: serde_json::Value,
    },
    SubmitConformance {
        input: serde_json::Value,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RoleContextSection {
    Index,
    Identity,
    Task,
    Attempt,
    TaskProfiles,
    ProjectPolicy,
    VerificationCatalog,
    SelectedChecks,
    ExplorerDecisions,
    ApprovedPlan,
    ActiveReview,
    CompletedFinalReview,
    ReviewFeedback,
    ReviewBudgets,
    CheckResults,
    Guidance,
    GuidanceContract,
    SetupContract,
    Commands,
    CurrentExplorerEvidence,
    OrdinaryReviewEvidence,
    HumanApprovalContext,
    FinalRepairRecheck,
    ManagerFeedback,
    ManagerFeedbackBlocker,
    RepairHandoffTemplate,
    StructuredPlan,
    ImplementationCapsule,
    ProjectLedger,
    Lessons,
    Ledger,
}

impl RoleOperation {
    pub(crate) fn wants_lessons(&self) -> Result<bool> {
        match self {
            Self::Context | Self::ContextIndex => Ok(true),
            Self::ContextPage { cursor } => {
                let cursor = RoleContextCursor::parse(cursor)?;
                Ok(cursor.page == 0
                    && matches!(
                        cursor.section,
                        RoleContextSection::Index | RoleContextSection::Lessons
                    ))
            }
            _ => Ok(false),
        }
    }
}

impl RoleContextSection {
    pub(crate) fn parse(name: &str) -> Result<Self> {
        serde_json::from_value(serde_json::Value::String(name.to_owned()))
            .context("unknown role context section")
    }
}

pub(crate) struct RoleContextCursor {
    pub section: RoleContextSection,
    pub page: usize,
    pub revision: String,
    pub scope: String,
    pub search: Option<String>,
}

impl RoleContextCursor {
    pub(crate) fn parse(cursor: &str) -> Result<Self> {
        if cursor.len() > 128
            || !cursor
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
        {
            bail!("role context cursor exceeds 128 bytes or contains invalid characters")
        }
        let fields = cursor.split(':').collect::<Vec<_>>();
        let (fields, search) = match fields.as_slice() {
            ["v1", "ledger", _, _, _, term] if !term.is_empty() && term.len() <= 32 => {
                (&fields[..5], Some((*term).to_owned()))
            }
            ["v1", "ledger", ..] => bail!("invalid project ledger cursor"),
            _ => (fields.as_slice(), None),
        };
        let ["v1", section, page, revision, scope] = fields else {
            bail!("role context cursor has an unsupported version or shape")
        };
        let section = RoleContextSection::parse(section)?;
        if page.is_empty()
            || page.len() > 6
            || !page.bytes().all(|byte| byte.is_ascii_digit())
            || (page.len() > 1 && page.starts_with('0'))
        {
            bail!("role context page must be a canonical decimal with at most six digits")
        }
        for digest in [revision, scope] {
            if digest.len() != 32
                || !digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            {
                bail!("role context cursor digests must each contain 32 lowercase hex digits")
            }
        }
        Ok(Self {
            section,
            page: page.parse()?,
            revision: (*revision).to_owned(),
            scope: (*scope).to_owned(),
            search,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleResponse {
    pub ok: bool,
    pub result: serde_json::Value,
    pub error: Option<String>,
}

const RESPONSE_FRAME_BYTES: usize = 1024 * 1024;

pub(crate) fn context_payload_limit() -> Result<usize> {
    let envelope = RoleResponse {
        ok: true,
        result: serde_json::Value::Null,
        error: None,
    };
    let overhead = serde_json::to_vec(&envelope)?.len() - "null".len() + 1;
    Ok(RESPONSE_FRAME_BYTES - overhead)
}

pub fn bind(app: &Application) -> Result<UnixListener> {
    let socket = &app.paths.role_socket;
    remove_stale_socket(socket)?;
    let listener = UnixListener::bind(socket)
        .with_context(|| format!("bind role socket {}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub async fn serve_bound(
    app: Application,
    listener: UnixListener,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    serve_bound_with_limits(
        app,
        listener,
        stop,
        MAX_FIRST_FRAME_CONNECTIONS,
        FIRST_FRAME_DEADLINE,
    )
    .await
}

async fn serve_bound_with_limits(
    app: Application,
    listener: UnixListener,
    mut stop: watch::Receiver<bool>,
    max_first_frame_connections: usize,
    first_frame_deadline: std::time::Duration,
) -> Result<()> {
    let first_frame_admission = Arc::new(Semaphore::new(max_first_frame_connections));
    loop {
        let permit = tokio::select! {
            permit = Arc::clone(&first_frame_admission).acquire_owned() => {
                permit.map_err(|_| anyhow::anyhow!("role first-frame admission closed"))?
            }
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() { return Ok(()) }
                continue
            }
        };
        let stream = tokio::select! {
            accepted = listener.accept() => accepted?.0,
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() { return Ok(()) }
                continue
            }
        };
        let app = app.clone();
        let connection_stop = stop.clone();
        tokio::spawn(async move {
            if let Err(error) =
                handle(stream, app, connection_stop, first_frame_deadline, permit).await
            {
                tracing::warn!(error = %error, "role request failed");
            }
        });
    }
}

async fn handle(
    stream: UnixStream,
    app: Application,
    mut stop: watch::Receiver<bool>,
    first_frame_deadline: std::time::Duration,
    first_frame_permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<()> {
    let peer = RolePeer::from_stream(&stream)?;
    let peer_pid = peer.pid();
    let connection_nonce = uuid::Uuid::new_v4().to_string();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let first_frame_result = {
        let mut bounded_reader = (&mut reader).take(1024 * 1024);
        let first_frame =
            tokio::time::timeout(first_frame_deadline, bounded_reader.read_line(&mut line));
        tokio::pin!(first_frame);
        loop {
            tokio::select! {
                biased;
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        return Ok(())
                    }
                }
                result = &mut first_frame => break result,
            }
        }
    };
    first_frame_result.map_err(|_| anyhow::anyhow!("role first-frame deadline expired"))??;
    drop(first_frame_permit);
    let request: RoleRequest = serde_json::from_str(&line)?;
    let waiting = matches!(request.operation, RoleOperation::WaitForManagerNotice);
    let operation_kind = match &request.operation {
        RoleOperation::Context => "context",
        RoleOperation::ContextRole => "context_role",
        RoleOperation::WaitForManagerNotice => "wait_for_manager_notice",
        RoleOperation::ClaimManagerNotice => "claim_manager_notice",
        RoleOperation::McpToolsListed | RoleOperation::AgyToolsListed { .. } => "mcp_tools_listed",
        RoleOperation::AgyHook { .. } => "agy_hook",
        RoleOperation::McpTool { .. } => "mcp_tool",
        RoleOperation::ContextIndex => "context_index",
        RoleOperation::ContextPage { .. } => "context_page",
        RoleOperation::Report { .. } => "report",
        RoleOperation::Hook { .. } => "hook",
        RoleOperation::PermissionRequest { .. } => "permission_request",
        RoleOperation::ProposeTransition { .. } => "transition_proposal",
        RoleOperation::AcknowledgeGuidance { .. } => "guidance_acknowledgment",
        RoleOperation::SetupRead { .. } => "trip_setup_read",
        RoleOperation::RecordExplorerDecision { .. } => "trip_explorer_decision",
        RoleOperation::ConfigureLanes { .. } => "trip_lane_configuration",
        RoleOperation::RequestIntegration { .. } => "trip_integration_request",
        RoleOperation::YieldLane { .. } => "trip_lane_yield",
        RoleOperation::SelectChecks { .. } => "trip_check_selection",
        RoleOperation::SubmitConformance { .. } => "trip_conformance",
    };
    if !reader.buffer().is_empty() {
        crate::permissions::expire_connection(
            &app.store,
            &connection_nonce,
            "permission IPC request contained trailing bytes",
        )?;
        bail!("role IPC accepts exactly one newline-framed request per connection")
    }
    let dispatch = dispatch(request, &app, peer, &connection_nonce);
    tokio::pin!(dispatch);
    let mut trailing = [0_u8; 1];
    let dispatched = tokio::select! {
        biased;
        _ = stop.wait_for(|stopping| *stopping), if waiting => return Ok(()),
        read = reader.read(&mut trailing) => {
            let (reason, message) = match read {
                // A terminal keystroke can win the bridge's select and drop its wait.
                Ok(0) if waiting => return Ok(()),
                Err(error) if cancelled_wait(waiting, &error) => return Ok(()),
                Ok(0) => (
                    "permission IPC connection disconnected before response delivery",
                    "role IPC client disconnected before response delivery".to_owned(),
                ),
                Ok(_) => (
                    "permission IPC request contained trailing bytes",
                    "role IPC accepts exactly one newline-framed request per connection".to_owned(),
                ),
                Err(error) => (
                    "permission IPC connection failed before response delivery",
                    format!("role IPC connection failed before response delivery: {error}"),
                ),
            };
            crate::permissions::expire_connection(&app.store, &connection_nonce, reason)?;
            bail!("{message}")
        }
        result = &mut dispatch => result,
    };
    let (response, attribution) = match dispatched {
        Ok(DispatchResult {
            result,
            attribution,
        }) => (
            RoleResponse {
                ok: true,
                result,
                error: None,
            },
            attribution,
        ),
        Err(error) => {
            if let Err(sink_error) = app.diagnostics.record(
                "warn", "role.ipc.rejected", "task_cli", "rejected", None,
                serde_json::json!({"peer_pid": peer_pid, "operation_kind": operation_kind, "cause": format!("{error:#}")}),
            ) {
                let _ = crate::diagnostics::write_degraded_marker(
                    app.diagnostics.root(), &format!("role IPC rejection log failed: {sink_error:#}"),
                );
            }
            (
                RoleResponse {
                    ok: false,
                    result: serde_json::Value::Null,
                    error: Some(format!("{error:#}")),
                },
                None,
            )
        }
    };
    send_response(
        &app,
        &mut writer,
        &connection_nonce,
        waiting,
        response,
        attribution,
    )
    .await
}

fn cancelled_wait(waiting: bool, error: &std::io::Error) -> bool {
    waiting
        && matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionAborted
        )
}

async fn response_store<T: Send + 'static>(
    app: &Application,
    operation: impl FnOnce(&crate::store::Store) -> Result<T> + Send + 'static,
) -> Result<T> {
    let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
    let store = app.store.clone();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation(&store)
    })
    .await?
}

async fn send_response(
    app: &Application,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    connection_nonce: &str,
    waiting: bool,
    mut response: RoleResponse,
    attribution: Option<(ExecutionContext, crate::ledger::LessonResponse)>,
) -> Result<()> {
    let mut frame = match serde_json::to_vec(&response) {
        Ok(encoded) => encoded,
        Err(error) => {
            let nonce = connection_nonce.to_owned();
            response_store(app, move |store| {
                crate::permissions::mark_response_delivery_unknown(
                    store,
                    &nonce,
                    "permission response serialization failed before local delivery completed",
                )
            })
            .await?;
            return Err(error.into());
        }
    };
    // Hash the complete frame, including the delimiter consumed by read_line.
    frame.push(b'\n');
    let receipt = if let Some((context, lesson)) = attribution.filter(|_| {
        response.ok
            && (response.result["section"] == "lessons" || response.result.get("lessons").is_some())
    }) {
        anyhow::ensure!(
            lesson.request_id == connection_nonce,
            "lesson request identity changed"
        );
        let deadline = crate::ledger::lesson_deadline();
        let reserve = response_store(app, move |store| {
            if std::time::Instant::now() >= deadline {
                return Ok(None);
            }
            Ok(
                crate::ledger::reserve_lesson_response(store, &context, &lesson, &frame, deadline)?
                    .map(|receipt| (frame, receipt)),
            )
        });
        let reserved = match tokio::time::timeout_at(deadline.into(), reserve).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "lesson reservation unavailable");
                None
            }
            Err(_) => None,
        };
        if let Some((bytes, receipt)) = reserved {
            frame = bytes;
            Some(receipt)
        } else {
            if response.result["section"] == "lessons" {
                response = RoleResponse {
                    ok: false,
                    result: serde_json::Value::Null,
                    error: Some("role context is stale; restart context retrieval".into()),
                };
            } else {
                response
                    .result
                    .as_object_mut()
                    .context("expected direct context")?
                    .remove("lessons");
            }
            frame = serde_json::to_vec(&response)?;
            frame.push(b'\n');
            None
        }
    } else {
        None
    };
    let write_result = async {
        writer.write_all(&frame).await?;
        writer.flush().await
    }
    .await;
    if let Err(error) = write_result {
        if cancelled_wait(waiting, &error) {
            return Ok(());
        }
        // A reserved lesson without a successful flush stays unknown.
        if receipt.is_none() {
            let nonce = connection_nonce.to_owned();
            response_store(app, move |store| {
                crate::permissions::mark_response_delivery_unknown(
                    store, &nonce,
                    "permission response socket write or flush failed; delivery is unknown and replay is prohibited",
                )
            }).await?;
        }
        return Err(error.into());
    }
    if let Some(receipt) = receipt {
        response_store(app, move |store| {
            crate::ledger::confirm_lesson_response(store, receipt)
        })
        .await?;
    } else if !waiting {
        let nonce = connection_nonce.to_owned();
        response_store(app, move |store| {
            crate::permissions::mark_response_delivered(store, &nonce)
        })
        .await?;
    }
    Ok(())
}

fn role_invocation(context: &ExecutionContext) -> (&str, &str, &str, &str) {
    match context {
        ExecutionContext::Trip(context) => (
            &context.session_id,
            &context.role_generation_id,
            &context.credential_id,
            &context.transcript_epoch,
        ),
        ExecutionContext::SingleAgent(context) => (
            &context.session_id,
            &context.role_generation_id,
            &context.credential_id,
            &context.transcript_epoch,
        ),
    }
}

async fn validate_request_peer(
    app: &Application,
    credential: &str,
    peer: RolePeer,
    catalog: Option<Vec<String>>,
    attended_tool: Option<String>,
    manager_notice: bool,
) -> Result<(ExecutionContext, RolePeerProvenance)> {
    let initial = app.store.execution_context(credential)?;
    let (session_id, generation_id, _, _) = role_invocation(&initial);
    app.supervisor
        .await_role_attachment(session_id, generation_id)
        .await?;

    let permit = Arc::clone(&app.blocking_operations)
        .acquire_owned()
        .await
        .context("blocking operation admission is unavailable")?;
    let app = app.clone();
    let credential = credential.to_owned();
    tokio::task::spawn_blocking(move || {
        // A disconnected client can drop the waiter while peer inventory runs.
        let _permit = permit;
        let context = match &initial {
            ExecutionContext::Trip(_) => {
                ExecutionContext::Trip(app.store.role_context(&credential)?)
            }
            ExecutionContext::SingleAgent(_) => {
                let context = app.store.execution_context(&credential)?;
                if !matches!(&context, ExecutionContext::SingleAgent(_)) {
                    bail!("role credential changed execution branch during supervisor attachment")
                }
                context
            }
        };
        let invocation = role_invocation(&context);
        if invocation != role_invocation(&initial) {
            bail!("role credential changed session, generation, or invocation during supervisor attachment")
        }
        let provenance = app
            .supervisor
            .validate_role_peer(invocation.0, invocation.1, peer)?;
        match &context {
            ExecutionContext::Trip(role) if role.provider == crate::domain::Provider::Codex => {
                let connection = app.store.lock()?;
                crate::store::require_codex_trip_peer(
                    &connection, invocation.0, &role.role.to_string(), &provenance, None,
                )?;
                if manager_notice
                    && (role.role != crate::domain::RoleKind::Manager
                        || !crate::store::interactive_codex_manager(&connection, &role.session_id)?)
                {
                    bail!("Manager notices require an interactive Codex TRIP Manager")
                }
            }
            _ if manager_notice => bail!("Manager notices require a Codex TRIP role"),
            _ => {}
        }
        if let Some(catalog) = catalog {
            app.supervisor.record_role_tool_inventory((invocation.0, invocation.1, invocation.3), &provenance, app.executable_path(), &catalog)?;
        }
        if let Some(tool) = attended_tool {
            app.supervisor.require_returned_role_helper((invocation.0, invocation.1, invocation.3), &provenance, &tool)?;
        }
        Ok((context, provenance))
    })
    .await
    .context("join role peer validation")?
}

/// A Single agent credential reaches its own context, result report, native
/// hooks and permission requests, which wait for a person's decision. TRIP
/// manager, setup, lane and check operations and every human control are not
/// part of its channel.
async fn dispatch_single_agent(
    request: RoleRequest,
    app: &Application,
    context: crate::domain::SingleAgentContext,
    provenance: RolePeerProvenance,
    connection_nonce: &str,
) -> Result<serde_json::Value> {
    match request.operation {
        RoleOperation::McpToolsListed | RoleOperation::AgyToolsListed { .. } => Ok(serde_json::Value::Null),
        RoleOperation::ContextRole => Ok(serde_json::json!("single_agent")),
        RoleOperation::Report { report } => {
            response_store(app, move |store| store.save_single_agent_result(&context, &report)).await
        }
        RoleOperation::Hook { envelope } => {
            app.store
                .save_single_agent_hook_event(&context, &envelope, &provenance)
        }
        RoleOperation::PermissionRequest { envelope } => {
            if envelope
                .payload
                .get("hook_event_name")
                .and_then(serde_json::Value::as_str)
                != Some("PermissionRequest")
            {
                bail!("permission bridge accepts only PermissionRequest hook events")
            }
            app.store
                .save_single_agent_hook_event(&context, &envelope, &provenance)?;
            app.permission_request(
                &crate::permissions::PermissionActor::single_agent(&app.store, &context)?,
                &request.credential,
                &envelope.payload,
                connection_nonce,
            )
            .await
        }
        _ => bail!("A Single agent can only read its context, report its result and send its native hooks and permission requests through the role channel"),
    }
}

struct DispatchResult {
    result: serde_json::Value,
    attribution: Option<(ExecutionContext, crate::ledger::LessonResponse)>,
}

impl DispatchResult {
    fn plain(result: serde_json::Value) -> Self {
        Self {
            result,
            attribution: None,
        }
    }
}

async fn dispatch_context(
    app: &Application,
    context: ExecutionContext,
    operation: RoleOperation,
    connection_nonce: &str,
) -> Result<DispatchResult> {
    let application = app.clone();
    let (base, context, operation, projection_changes) = response_store(app, move |store| {
        // A connection-local guard for this response only. Cursor revisions remain content based.
        let projection_changes = store.lock()?.total_changes();
        let base = application.context_base(&context, &operation)?;
        Ok((base, context, operation, projection_changes))
    })
    .await?;
    let recall = if base.get("project_ledger").is_some() && operation.wants_lessons()? {
        let actor = context.clone();
        let deadline = crate::ledger::lesson_deadline();
        let read = response_store(app, move |store| {
            Ok(crate::ledger::recall_lessons(store, &actor, deadline))
        });
        match tokio::time::timeout_at(deadline.into(), read).await {
            Ok(result) => result?,
            Err(_) => None,
        }
    } else {
        None
    };
    let application = app.clone();
    let request_id = connection_nonce.to_owned();
    response_store(app, move |_| {
        let (result, selection) = application.finish_context(&context, &operation, base, recall)?;
        let attribution = if let Some(selection) = selection {
            let projection_revision = match operation {
                RoleOperation::Context => crate::store::json_hash(&result)?,
                _ => result["revision"]
                    .as_str()
                    .context("missing lesson page revision")?
                    .to_owned(),
            };
            Some((
                context,
                crate::ledger::LessonResponse {
                    request_id,
                    projection_revision,
                    projection_changes,
                    selection,
                },
            ))
        } else {
            None
        };
        Ok(DispatchResult {
            result,
            attribution,
        })
    })
    .await
}

async fn dispatch(
    mut request: RoleRequest,
    app: &Application,
    peer: RolePeer,
    connection_nonce: &str,
) -> Result<DispatchResult> {
    let agy_connection = request
        .credential
        .strip_prefix("agy-role-")
        .map(str::to_owned);
    if let Some(session) = &agy_connection {
        uuid::Uuid::parse_str(session)?;
        let supervisor = app.supervisor.clone();
        let executable = app.executable_path().to_owned();
        let peer_copy = peer.clone();
        let session = session.clone();
        let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
        request.credential = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            supervisor.agy_role_credential(&session, peer_copy, &executable)
        })
        .await??;
    }
    let manager_notice = matches!(
        request.operation,
        RoleOperation::WaitForManagerNotice | RoleOperation::ClaimManagerNotice
    );
    let (context, provenance) = validate_request_peer(
        app,
        &request.credential,
        peer,
        match &request.operation {
            RoleOperation::McpToolsListed => Some(Vec::new()),
            RoleOperation::AgyToolsListed { names } => Some(names.clone()),
            _ => None,
        },
        match &request.operation {
            RoleOperation::McpTool { name, .. } => Some(name.clone()),
            _ => None,
        },
        manager_notice,
    )
    .await?;
    let provider = match &context {
        ExecutionContext::Trip(c) => c.provider,
        ExecutionContext::SingleAgent(c) => c.provider,
    };
    if provider == crate::domain::Provider::Agy {
        let (session, _, _, _) = role_invocation(&context);
        if agy_connection.as_deref() != Some(session) {
            bail!("AGY requires a managed role connection")
        }
        if let RoleOperation::McpTool { name, arguments } = &request.operation {
            if let Some(query) = crate::providers::agy_directory::query(name, arguments)? {
                let supervisor = app.supervisor.clone();
                let (session, _, _, epoch) = role_invocation(&context);
                let (session, epoch) = (session.to_owned(), epoch.to_owned());
                let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
                return tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    supervisor.agy_directory(&session, &epoch, query)
                })
                .await?
                .map(DispatchResult::plain);
            }
        }
        match &request.operation {
            RoleOperation::AgyHook { payload } => {
                let bound: crate::domain::HookInvocation = match &context {
                    ExecutionContext::Trip(c) => c.into(),
                    ExecutionContext::SingleAgent(c) => c.into(),
                };
                let supervisor = app.supervisor.clone();
                let payload = payload.clone();
                let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
                return tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    supervisor.agy_hook(&bound, &provenance, &payload)
                })
                .await?
                .map(DispatchResult::plain);
            }
            RoleOperation::AgyToolsListed { .. }
            | RoleOperation::ContextRole
            | RoleOperation::McpTool { .. } => {}
            _ => bail!("AGY accepts only native hook and scoped MCP operations"),
        }
    }
    if let RoleOperation::McpTool { name, arguments } = &request.operation {
        let role = match &context {
            ExecutionContext::Trip(context) => context.role.to_string(),
            ExecutionContext::SingleAgent(_) => "single_agent".to_owned(),
        };
        request.operation = if provider == crate::domain::Provider::Agy {
            crate::providers::agy_role_tools::reserved_operation(name, arguments)?
        } else {
            crate::providers::agy_role_tools::attended_operation(&role, name, arguments)?
        };
    }
    if matches!(
        request.operation,
        RoleOperation::Context | RoleOperation::ContextIndex | RoleOperation::ContextPage { .. }
    ) {
        return dispatch_context(app, context, request.operation, connection_nonce).await;
    }
    let context = match context {
        ExecutionContext::Trip(context) => context,
        ExecutionContext::SingleAgent(context) => {
            return dispatch_single_agent(request, app, context, provenance, connection_nonce)
                .await
                .map(DispatchResult::plain);
        }
    };
    match request.operation {
        RoleOperation::WaitForManagerNotice if manager_notice => {
            app.supervisor
                .wait_for_manager_notice(
                    &context.session_id,
                    &context.role_generation_id,
                    &context.transcript_epoch,
                )
                .await?;
            Ok(serde_json::Value::Null)
        }
        RoleOperation::ClaimManagerNotice if manager_notice => {
            let store = app.store.clone();
            let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                Ok(serde_json::json!(
                    store.claim_codex_manager_notice(&context)?
                ))
            })
            .await?
        }
        RoleOperation::AgyHook { .. }
        | RoleOperation::McpTool { .. }
        | RoleOperation::WaitForManagerNotice
        | RoleOperation::ClaimManagerNotice => {
            bail!("Unexpected native role operation")
        }
        RoleOperation::McpToolsListed | RoleOperation::AgyToolsListed { .. } => {
            Ok(serde_json::Value::Null)
        }
        RoleOperation::ContextRole => Ok(serde_json::json!(context.role.to_string())),
        RoleOperation::Context
        | RoleOperation::ContextIndex
        | RoleOperation::ContextPage { .. } => bail!("context operation already dispatched"),
        RoleOperation::Report { report } => {
            response_store(app, move |store| store.save_role_result(&context, &report)).await
        }
        RoleOperation::Hook { envelope } => {
            app.store.save_hook_event(&context, &envelope, &provenance)
        }
        RoleOperation::PermissionRequest { envelope } => {
            if envelope
                .payload
                .get("hook_event_name")
                .and_then(serde_json::Value::as_str)
                != Some("PermissionRequest")
            {
                bail!("permission bridge accepts only PermissionRequest hook events")
            }
            app.store
                .save_hook_event(&context, &envelope, &provenance)?;
            app.permission_request(
                &crate::permissions::PermissionActor::from(&context),
                &request.credential,
                &envelope.payload,
                connection_nonce,
            )
            .await
        }
        RoleOperation::ProposeTransition {
            operation_id,
            phase,
            evidence,
        } => app
            .store
            .save_transition_proposal(&context, &operation_id, &phase, &evidence),
        RoleOperation::AcknowledgeGuidance { guidance_id } => {
            app.store.acknowledge_guidance(&context, &guidance_id)
        }
        RoleOperation::SetupRead { relative_path } => {
            crate::trip::setup_read(&app.store, &context, &relative_path)
        }
        RoleOperation::RecordExplorerDecision { input } => {
            crate::trip::record_explorer_decision(&app.store, &context, &input)
        }
        RoleOperation::ConfigureLanes { input } => {
            crate::trip::configure_lanes(&app.store, &context, &input)
        }
        RoleOperation::RequestIntegration { input } => {
            crate::trip::request_integration(&app.store, &context, &input)
        }
        RoleOperation::YieldLane { input } => crate::trip::yield_lane(&app.store, &context, &input),
        RoleOperation::SelectChecks { input } => {
            crate::trip::select_checks(&app.store, &context, &input)
        }
        RoleOperation::SubmitConformance { input } => {
            crate::trip::submit_conformance(&app.store, &context, &input)
        }
    }
    .map(DispatchResult::plain)
}

pub async fn request(socket: &Path, request: &RoleRequest) -> Result<RoleResponse> {
    let mut stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connect role socket {}", socket.display()))?;
    stream.write_all(&serde_json::to_vec(request)?).await?;
    stream.write_all(b"\n").await?;
    let mut line = String::new();
    BufReader::new(stream)
        .take(RESPONSE_FRAME_BYTES as u64)
        .read_line(&mut line)
        .await?;
    let response: RoleResponse = serde_json::from_str(&line)?;
    if !response.ok {
        bail!(
            "{}",
            response
                .error
                .clone()
                .unwrap_or_else(|| "role operation failed".to_owned())
        )
    }
    Ok(response)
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

#[derive(Clone)]
pub(crate) struct RolePeer {
    pid: u32,
    #[cfg(target_os = "macos")]
    audit_token: crate::control::AuditToken,
}

impl RolePeer {
    #[cfg(target_os = "macos")]
    fn from_stream(stream: &UnixStream) -> Result<Self> {
        let audit_token = crate::control::AuditToken::from_stream(stream)?;
        let pid = audit_token.same_user_pid()?;
        audit_token.validate_live()?;
        Ok(Self { pid, audit_token })
    }

    #[cfg(target_os = "linux")]
    fn from_stream(stream: &UnixStream) -> Result<Self> {
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut credentials as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error()).context("read role peer credentials");
        }
        if length as usize != std::mem::size_of::<libc::ucred>() {
            bail!("role peer credentials have an unexpected size")
        }
        Ok(Self {
            pid: same_user_role_pid(credentials.pid, credentials.uid)?,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn from_stream(_stream: &UnixStream) -> Result<Self> {
        bail!("role peer identity is unsupported on this platform")
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn revalidate(&self) -> Result<()> {
        #[cfg(target_os = "macos")]
        self.audit_token.validate_live()?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn same_user_role_pid(pid: libc::pid_t, uid: libc::uid_t) -> Result<u32> {
    if uid != unsafe { libc::geteuid() } || pid <= 0 {
        bail!("role socket requires a same-user peer with a valid PID")
    }
    Ok(pid as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InstancePaths;
    use crate::store::Store;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_role_peer_requires_a_live_same_user_pid_at_admission() {
        let (server, _client) = UnixStream::pair().unwrap();
        let peer = RolePeer::from_stream(&server).unwrap();
        assert_eq!(peer.pid(), std::process::id());
        let euid = unsafe { libc::geteuid() };
        assert!(same_user_role_pid(1, euid ^ 1).is_err());
        assert!(same_user_role_pid(0, euid).is_err());
        assert!(same_user_role_pid(-1, euid).is_err());
    }

    #[test]
    fn context_cursor_grammar_and_wire_operations_are_strict() {
        let cursor = format!(
            "v1:current_explorer_evidence:999999:{}:{}",
            "ab".repeat(16),
            "cd".repeat(16)
        );
        assert!(cursor.len() <= 128);
        let parsed = RoleContextCursor::parse(&cursor).unwrap();
        assert_eq!(parsed.section, RoleContextSection::CurrentExplorerEvidence);
        assert_eq!(parsed.page, 999999);
        for invalid in [
            cursor.replace("v1:", "v2:"),
            cursor.replace("current_explorer_evidence", "secrets"),
            cursor.replace(":999999:", ":1000000:"),
            cursor.replace(":999999:", ":01:"),
            cursor.replace("ab", "AB"),
            format!("{cursor}:extra"),
            format!("{cursor}{}", "a".repeat(128 - cursor.len())),
            format!("{cursor}{}", "a".repeat(129 - cursor.len())),
        ] {
            assert!(RoleContextCursor::parse(&invalid).is_err(), "{invalid}");
        }
        assert_eq!(
            serde_json::to_value(RoleOperation::Context).unwrap(),
            serde_json::json!({"kind":"context"})
        );
        assert_eq!(
            serde_json::to_value(RoleOperation::ContextIndex).unwrap(),
            serde_json::json!({"kind":"context_index"})
        );
        let page: RoleOperation =
            serde_json::from_value(serde_json::json!({"kind":"context_page","cursor":cursor}))
                .unwrap();
        assert!(matches!(page, RoleOperation::ContextPage { .. }));
    }

    fn test_application() -> (std::path::PathBuf, Application) {
        let root = std::env::temp_dir().join(format!(
            "agenticjira-role-admission-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let app = Application::new(paths, store, std::env::current_exe().unwrap()).unwrap();
        (root, app)
    }

    #[tokio::test]
    async fn lesson_receipt_tracks_the_flushed_frame_and_leaves_failed_delivery_unknown(
    ) -> Result<()> {
        use crate::domain::{Provider, RoleContext, RoleKind};
        use crate::ledger::LessonResponse;
        use serde_json::json;
        use sha2::{Digest, Sha256};

        let (root, app) = test_application();
        let context = ExecutionContext::Trip(RoleContext {
            project_id: "p".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            role_generation_id: "g".into(),
            session_id: "s".into(),
            credential_id: "c".into(),
            transcript_epoch: "epoch".into(),
            role: RoleKind::Manager,
            provider: Provider::Codex,
            configuration_revision: 1,
            lane_id: "default".into(),
            permissions: vec![],
        });
        {
            let db = app.store.lock()?;
            db.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('p','Project','/unavailable','repo','base','now','now');
                 INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                 VALUES('t','p','Readiness','in_progress','now','now');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('a','t','ctx','planning','base',1,'running','now','now');
                 INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('w','a','repo','/unavailable','base','base','{}','ready','now','now');
                 INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES('g','a','manager','codex',1,1,'running','auth','now','now');
                 INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                 VALUES('s','g','codex','running','{}','1','epoch','now','now');
                 INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                 VALUES('c','g','synthetic',json_array('read_context'),'now');"
            )?;
        }
        let recall = crate::ledger::seed_lesson_selection(&app.store, &root, &context)?;
        let latest: i64 = app.store.lock()?.query_row(
            "SELECT max(sequence) FROM project_ledger WHERE project_id='p'",
            [],
            |row| row.get(0),
        )?;
        let mut base = json!({"task":"required".repeat(700),"project_ledger":{"latest":latest}});
        for name in [
            "identity",
            "attempt",
            "task_profiles",
            "project_policy",
            "verification_catalog",
            "selected_checks",
            "explorer_decisions",
            "approved_plan",
            "active_review",
            "completed_final_review",
            "review_feedback",
            "review_budgets",
            "check_results",
            "guidance",
            "guidance_contract",
            "setup_contract",
            "commands",
            "current_explorer_evidence",
            "ordinary_review_evidence",
            "human_approval_context",
            "final_repair_recheck",
            "manager_feedback",
            "manager_feedback_blocker",
        ] {
            base[name] = json!(name);
        }
        let (index, index_selection) = app.finish_context(
            &context,
            &RoleOperation::ContextIndex,
            base.clone(),
            Some(recall.clone()),
        )?;
        assert!(index_selection.is_none());
        let required_revision = crate::store::json_hash(&base)?;
        assert_eq!(index["revision"], required_revision);
        assert!(index["next"].is_string());
        let mut changed = base.clone();
        changed["task"] = json!("revised");
        for initially_present in [true, false] {
            let (mut current, _) = app.finish_context(
                &context,
                &RoleOperation::ContextIndex,
                base.clone(),
                initially_present.then(|| recall.clone()),
            )?;
            assert_eq!(current["next"], index["next"]);
            let mut entries = Vec::new();
            loop {
                assert_eq!(current["revision"], required_revision);
                assert!(serde_json::to_vec(&current)?.len() < 4096);
                let visible = current["entries"].as_array().unwrap();
                let expected = initially_present && current["page"] == 0;
                assert_eq!(
                    visible.iter().filter(|e| e["name"] == "lessons").count(),
                    expected as usize
                );
                entries.extend(visible.iter().filter(|e| e["name"] != "lessons").cloned());
                let Some(cursor) = current["next"].as_str() else {
                    break;
                };
                let request = RoleOperation::ContextPage {
                    cursor: cursor.into(),
                };
                assert!(!request.wants_lessons()?);
                (current, _) = app.finish_context(
                    &context,
                    &request,
                    base.clone(),
                    (!initially_present).then(|| recall.clone()),
                )?;
            }
            let mut names = base
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            names.sort_unstable();
            assert_eq!(
                entries
                    .iter()
                    .map(|e| e["name"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                names
            );

            let task = entries.iter().find(|e| e["name"] == "task").unwrap();
            assert!(task["pages"].as_u64().unwrap() > 1);
            let mut next = task["first"].clone();
            let mut available = !initially_present;
            let mut text = String::new();
            while let Some(cursor) = next.as_str() {
                let request = RoleOperation::ContextPage {
                    cursor: cursor.into(),
                };
                assert!(!request.wants_lessons()?);
                let (part, attribution) = app.finish_context(
                    &context,
                    &request,
                    base.clone(),
                    available.then(|| recall.clone()),
                )?;
                assert!(attribution.is_none());
                assert_eq!(part["revision"], required_revision);
                text.push_str(part["chunk"].as_str().unwrap());
                next = part["next"].clone();
                available = !available;
            }
            assert_eq!(text, serde_json::to_string(&base["task"])?);
        }
        let search = RoleOperation::ContextPage {
            cursor: format!(
                "v1:ledger:0:{}:{}:startup",
                &required_revision[..32],
                index["scope"].as_str().unwrap()
            ),
        };
        assert!(!search.wants_lessons()?);
        let (history, _) = app.finish_context(&context, &search, base.clone(), None)?;
        assert_eq!(history["section"], "ledger");
        assert_eq!(
            app.finish_context(&context, &search, base.clone(), Some(recall.clone()))?
                .0,
            history
        );
        let entry = index["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "lessons")
            .unwrap();
        assert_eq!(entry["pages"], 1);
        let operation = RoleOperation::ContextPage {
            cursor: entry["first"].as_str().unwrap().to_owned(),
        };
        let (result, selection) =
            app.finish_context(&context, &operation, base.clone(), Some(recall.clone()))?;
        assert_ne!(result["revision"], index["revision"]);
        assert_eq!(
            RoleContextCursor::parse(entry["first"].as_str().unwrap())?.revision,
            &result["revision"].as_str().unwrap()[..32]
        );
        let mut revised = recall.clone();
        revised.hints[0]["observation"] = json!("The observation changed.");
        assert!(app
            .finish_context(&context, &operation, base.clone(), Some(revised))
            .unwrap_err()
            .to_string()
            .contains("stale"));
        let required = RoleOperation::ContextPage {
            cursor: index["entries"][0]["first"].as_str().unwrap().into(),
        };
        let continuation = RoleOperation::ContextPage {
            cursor: index["next"].as_str().unwrap().into(),
        };
        for request in [&operation, &required, &search, &continuation] {
            assert!(app
                .finish_context(&context, request, changed.clone(), Some(recall.clone()))
                .unwrap_err()
                .to_string()
                .contains("stale"));
        }
        assert!(app
            .finish_context(&context, &operation, base.clone(), None)
            .unwrap_err()
            .to_string()
            .contains("stale"));
        let selection = selection.unwrap();
        let revision = result["revision"].as_str().unwrap().to_owned();
        let attribution = |request: &str| {
            Some((
                context.clone(),
                LessonResponse {
                    request_id: request.into(),
                    projection_revision: revision.clone(),
                    projection_changes: app.store.lock().unwrap().total_changes(),
                    selection: selection.clone(),
                },
            ))
        };
        let page = RoleResponse {
            ok: true,
            error: None,
            result,
        };
        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        send_response(
            &app,
            &mut writer,
            "served",
            false,
            page.clone(),
            attribution("served"),
        )
        .await?;
        drop(writer);
        let mut frame = Vec::new();
        BufReader::new(client).read_until(b'\n', &mut frame).await?;
        let received: RoleResponse = serde_json::from_slice(&frame)?;
        assert_eq!(received.result, page.result);
        let content: serde_json::Value =
            serde_json::from_str(received.result["chunk"].as_str().unwrap())?;
        let receipt: String = app.store.lock()?.query_row(
            "SELECT json_array(project_id,task_id,attempt_id,role_generation_id,session_id,transcript_epoch,
                role,provider,json(references_json),projection_revision,response_digest)
             FROM lesson_receipts WHERE request_id='served' AND served_at IS NOT NULL",
            [], |r| r.get(0))?;
        let hint = &content[0];
        assert!(hint.get("root_id").is_none());
        assert!(received.result.get("projection_changes").is_none());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt)?,
            json!([
                "p","t","a","g","s","epoch","manager","codex",
                [{"entry_id":hint["reference"],"revision":hint["revision"],"apply_id":null,
                  "root_id":selection.references[0].root_id}],
                received.result["revision"],hex::encode(Sha256::digest(&frame))
            ])
        );

        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        let stale = attribution("stale");
        app.store
            .lock()?
            .execute("UPDATE tasks SET version=version+1 WHERE id='t'", [])?;
        send_response(&app, &mut writer, "stale", false, page.clone(), stale).await?;
        drop(writer);
        let mut rejected = String::new();
        BufReader::new(client).read_line(&mut rejected).await?;
        assert!(!serde_json::from_str::<RoleResponse>(&rejected)?.ok);
        assert!(!rejected.contains(hint["reference"].as_str().unwrap()));

        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        let (result, direct_selection) = app.finish_context(
            &context,
            &RoleOperation::Context,
            base.clone(),
            Some(recall),
        )?;
        assert_eq!(direct_selection.as_ref(), Some(&selection));
        assert_eq!(crate::store::json_hash(&result)?, revision);
        assert_eq!(result["lessons"], content);
        let direct = RoleResponse {
            ok: true,
            error: None,
            result,
        };
        let (direct_server, direct_client) = UnixStream::pair()?;
        let (_, mut direct_writer) = direct_server.into_split();
        send_response(
            &app,
            &mut direct_writer,
            "direct-ok",
            false,
            direct.clone(),
            attribution("direct-ok"),
        )
        .await?;
        drop(direct_writer);
        let mut direct_frame = Vec::new();
        BufReader::new(direct_client)
            .read_until(b'\n', &mut direct_frame)
            .await?;
        assert_eq!(
            serde_json::from_slice::<RoleResponse>(&direct_frame)?.result,
            direct.result
        );
        let direct_digest: String = app.store.lock()?.query_row(
            "SELECT response_digest FROM lesson_receipts WHERE request_id='direct-ok' AND served_at IS NOT NULL",
            [], |row| row.get(0))?;
        assert_eq!(direct_digest, hex::encode(Sha256::digest(&direct_frame)));
        let (actor, mut stale) = attribution("direct").unwrap();
        stale.selection.memory_revision = "superseded".into();
        send_response(
            &app,
            &mut writer,
            "direct",
            false,
            direct,
            Some((actor, stale)),
        )
        .await?;
        drop(writer);
        let mut fallback = String::new();
        BufReader::new(client).read_line(&mut fallback).await?;
        let fallback: RoleResponse = serde_json::from_str(&fallback)?;
        assert!(fallback.ok);
        assert_eq!(fallback.result, base);

        let (server, client) = UnixStream::pair()?;
        drop(client);
        let (_, mut writer) = server.into_split();
        let error = send_response(
            &app,
            &mut writer,
            "failed",
            false,
            page,
            attribution("failed"),
        )
        .await
        .unwrap_err();
        assert!(error.is::<std::io::Error>());
        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        let index = RoleResponse {
            ok: true,
            error: None,
            result: index,
        };
        send_response(
            &app,
            &mut writer,
            "index",
            false,
            index,
            attribution("index"),
        )
        .await?;
        drop(writer);
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).await?;
        assert_eq!(
            serde_json::from_str::<RoleResponse>(&line)?.result["section"],
            "index"
        );
        let counts = app.store.lock()?.query_row(
            "SELECT count(*),sum(request_id='failed' AND served_at IS NULL) FROM lesson_receipts",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        assert_eq!(counts, (3, 1));
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn manager_notices_are_private_bridge_operations() -> Result<()> {
        use crate::providers::agy_role_tools::{attended_operation, reserved_operation};

        for operation in [
            RoleOperation::WaitForManagerNotice,
            RoleOperation::ClaimManagerNotice,
        ] {
            let wire = serde_json::to_value(operation)?;
            let name = wire["kind"].as_str().unwrap();
            let args = serde_json::json!({});
            assert!(reserved_operation(name, &args).is_err());
            assert!(attended_operation("manager", name, &args).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn first_frame_timeout_releases_admission_for_the_next_connection() {
        let (root, app) = test_application();
        let socket = app.paths.role_socket.clone();
        let listener = bind(&app).unwrap();
        let (stop_tx, stop) = watch::channel(false);
        let server = tokio::spawn(serve_bound_with_limits(
            app,
            listener,
            stop,
            1,
            std::time::Duration::from_millis(50),
        ));
        let _parked = UnixStream::connect(&socket).await.unwrap();
        let mut next = UnixStream::connect(&socket).await.unwrap();
        next.write_all(b"{\"credential\":\"unknown\",\"kind\":\"context\"}\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(next);
        let mut line = String::new();
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(20),
            reader.read_line(&mut line),
        )
        .await
        .is_err());
        tokio::time::timeout(
            std::time::Duration::from_millis(250),
            reader.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        let response: RoleResponse = serde_json::from_str(&line).unwrap();
        assert!(!response.ok);
        stop_tx.send(true).unwrap();
        server.await.unwrap().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn first_frame_disconnect_releases_admission_for_the_next_connection() {
        let (root, app) = test_application();
        let socket = app.paths.role_socket.clone();
        let listener = bind(&app).unwrap();
        let (stop_tx, stop) = watch::channel(false);
        let server = tokio::spawn(serve_bound_with_limits(
            app,
            listener,
            stop,
            1,
            std::time::Duration::from_secs(60),
        ));
        let disconnected = UnixStream::connect(&socket).await.unwrap();
        drop(disconnected);
        let mut next = UnixStream::connect(&socket).await.unwrap();
        next.write_all(b"{\"credential\":\"unknown\",\"kind\":\"context\"}\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(next);
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_millis(250),
            reader.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        let response: RoleResponse = serde_json::from_str(&line).unwrap();
        assert!(!response.ok);
        stop_tx.send(true).unwrap();
        server.await.unwrap().unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn shutdown_closes_a_parked_first_frame_reader() {
        let (root, app) = test_application();
        let socket = app.paths.role_socket.clone();
        let listener = bind(&app).unwrap();
        let (stop_tx, stop) = watch::channel(false);
        let server = tokio::spawn(serve_bound_with_limits(
            app,
            listener,
            stop,
            1,
            std::time::Duration::from_secs(60),
        ));
        let client = UnixStream::connect(&socket).await.unwrap();
        tokio::task::yield_now().await;
        stop_tx.send(true).unwrap();
        server.await.unwrap().unwrap();
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_millis(250),
            reader.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(read, 0);
        let _ = std::fs::remove_dir_all(root);
    }
}
