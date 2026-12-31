use crate::diagnostics::baseline::Stage;
use crate::domain::{ExecutionContext, HookEnvelope, RolePeerProvenance, RoleResultReport};
use crate::knowledge::delivery::DecisionInput;
use crate::operations::Application;
use anyhow::{bail, Context, Result};
use rusqlite::OptionalExtension;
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

mod admission;

use admission::{permission_connection, role_invocation, validate_request_peer};

const MAX_FIRST_FRAME_CONNECTIONS: usize = 64;
const FIRST_FRAME_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

// Nest the request so a generation-one reader cannot dispatch it as a bare operation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleFrame<T> {
    generation: u32,
    request: T,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleRequest {
    pub credential: String,
    #[serde(flatten)]
    pub operation: RoleOperation,
}

impl RoleRequest {
    pub(crate) fn decode_frame(bytes: &[u8]) -> Result<Self> {
        let frame: RoleFrame<Self> = serde_json::from_slice(bytes)?;
        if frame.generation != crate::protocol::GENERATION {
            bail!("Incompatible role protocol. {}", crate::protocol::GUIDANCE)
        }
        Ok(frame.request)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum CodexPolicyMismatch {
    #[error("Codex reported a different effective model")]
    Model,
    #[error("Unexpected Codex approval settings")]
    Approval,
    #[error("Codex reported a different sandbox")]
    Sandbox,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoleOperation {
    Context,
    /// Inspect only the role bound to the live credential and process. This
    /// lets an MCP client connect before a person submits the first task prompt.
    ContextRole,
    CodexPolicyMismatch {
        mismatch: CodexPolicyMismatch,
    },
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
    RepairCycles,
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

// The role socket transmits these exact messages. A rejected page can be
// requested again with a fresh index from the current invocation.
pub(crate) const STALE_PAGE: &str =
    "role context cursor is stale; restart with role context --index";
pub(crate) const STALE_OR_FOREIGN_PAGE: &str =
    "role context cursor is stale or belongs to another invocation; restart with role context --index";
pub(crate) const STALE_CONTEXT: &str = "role context is stale; restart context retrieval";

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
    let (local_stop, _) = watch::channel(None);
    let mut connections = tokio::task::JoinSet::<Result<()>>::new();
    let mut serving = loop {
        let intake = async {
            let permit = first_frame_admission.clone().acquire_owned().await?;
            let (stream, _) = listener.accept().await?;
            Ok::<_, anyhow::Error>((stream, permit))
        };
        let (stream, permit) = tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break Ok(()),
            Some(joined) = connections.join_next() => {
                if let Err(error) = joined.context("role connection failed").and_then(|r| r) {
                    break Err(error);
                }
                continue;
            }
            accepted = intake => match accepted {
                Ok(pair) => pair,
                Err(error) => break Err(error),
            },
        };
        let app = app.clone();
        let connection_stop = local_stop.subscribe();
        connections.spawn(async move {
            match handle(stream, app, connection_stop, first_frame_deadline, permit).await {
                Err(error) if error.is::<RoleFailure>() || error.is::<tokio::task::JoinError>() => {
                    Err(error)
                }
                Err(error) => {
                    tracing::warn!(error = %error, "role request failed");
                    Ok(())
                }
                Ok(()) => Ok(()),
            }
        });
    };
    drop(listener);
    let cutoff = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    local_stop.send_replace(Some(cutoff));
    app.close_permission_admission();
    // A missed shutdown deadline is a fault, never permission to drop an owner.
    while let Some(joined) = connections.join_next().await {
        if serving.is_ok() {
            serving = joined
                .context("role connection failed during shutdown")
                .and_then(|r| r);
            if serving.is_ok() && tokio::time::Instant::now() >= cutoff {
                serving = Err(anyhow::anyhow!(
                    "role connections did not close before the deadline"
                ));
            }
        }
    }
    serving?;
    anyhow::ensure!(
        first_frame_admission.available_permits() == max_first_frame_connections
            && app.permission_sessions.available_permits()
                == crate::operations::MAX_PERMISSION_SESSIONS,
        "Role connection ownership unresolved"
    );
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("Role worker or permission settlement could not be confirmed")]
struct RoleFailure;

async fn handle(
    stream: UnixStream,
    app: Application,
    mut stop: watch::Receiver<Option<tokio::time::Instant>>,
    first_frame_deadline: std::time::Duration,
    first_frame_permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<()> {
    let started = std::time::Instant::now();
    let peer = RolePeer::from_stream(&stream)?;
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
                    if changed.is_err() || stop.borrow().is_some() {
                        return Ok(())
                    }
                }
                result = &mut first_frame => break result,
            }
        }
    };
    first_frame_result.map_err(|_| anyhow::anyhow!("role first-frame deadline expired"))??;
    let request = RoleRequest::decode_frame(line.as_bytes())?;
    if matches!(request.operation, RoleOperation::PermissionRequest { .. }) {
        if !line.ends_with('\n') || !reader.buffer().is_empty() {
            bail!("role IPC accepts exactly one newline-framed request per connection")
        }
        let owner = match crate::operations::PermissionOwner::admit(&app, started) {
            Ok(owner) => owner,
            Err(_) => {
                let mut frame = serde_json::to_vec(&RoleResponse {
                    ok: false,
                    result: serde_json::Value::Null,
                    error: Some(
                        "Permission connection capacity unavailable. No decision was made.".into(),
                    ),
                })?;
                frame.push(b'\n');
                tokio::select! {
                    biased;
                    _ = stop.changed() => return Ok(()),
                    result = tokio::time::timeout(first_frame_deadline, writer.write_all(&frame)) => result??,
                }
                return Ok(());
            }
        };
        drop(first_frame_permit);
        return permission_connection(
            &owner,
            request,
            peer,
            connection_nonce,
            reader,
            writer,
            stop,
        )
        .await;
    }
    drop(first_frame_permit);
    let waiting = matches!(request.operation, RoleOperation::WaitForManagerNotice);
    let ordinary = ordinary_request(
        &app,
        request,
        peer,
        connection_nonce,
        &mut reader,
        &mut writer,
    );
    tokio::pin!(ordinary);
    tokio::select! {
        biased;
        _ = stop.changed() => {
            if waiting {
                return Ok(());
            }
            let cutoff = (*stop.borrow()).context(RoleFailure)?;
            tokio::time::timeout_at(cutoff, ordinary).await.context(RoleFailure)?
        }
        result = &mut ordinary => result,
    }
}

async fn ordinary_request(
    app: &Application,
    request: RoleRequest,
    peer: RolePeer,
    connection_nonce: String,
    reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
) -> Result<()> {
    let peer_pid = peer.pid();
    // Check before looking up a credential, including AGY's connection-bound exchange.
    let gate = app.supervisor.clone();
    let source = peer.clone();
    let permit = Stage::RoleSourcePermit
        .start()
        .result(Arc::clone(&app.blocking_operations).acquire_owned().await)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        gate.check_chat_role_source(&source)
    })
    .await??;
    let waiting = matches!(request.operation, RoleOperation::WaitForManagerNotice);
    let operation_kind = match &request.operation {
        RoleOperation::Context => "context",
        RoleOperation::ContextRole => "context_role",
        RoleOperation::CodexPolicyMismatch { .. } => "codex_policy_mismatch",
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
    let dispatch = dispatch(request, app, peer, &connection_nonce);
    tokio::pin!(dispatch);
    let mut trailing = [0_u8; 1];
    let dispatched = tokio::select! {
        biased;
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
        app,
        writer,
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

fn lesson_projection_matches(
    app: &Application,
    context: &ExecutionContext,
    mut base: serde_json::Value,
    current: &crate::ledger::LessonRecall,
    lesson: &crate::ledger::LessonResponse,
) -> Result<bool> {
    // Apply the same payload limits without validating the old cursor against a new revision.
    let (projection, displayed) = app.finish_context(
        context,
        &RoleOperation::Context,
        &mut base,
        Some(current.clone()),
    )?;
    Ok(displayed.as_ref() == Some(&lesson.selection)
        && crate::store::json_hash(&projection)? == lesson.projection_revision)
}

async fn send_response(
    app: &Application,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    connection_nonce: &str,
    waiting: bool,
    mut response: RoleResponse,
    mut attribution: Option<ContextDelivery>,
) -> Result<()> {
    if let Some(bound) = attribution
        .as_ref()
        .and_then(|delivery| delivery.decision.as_ref())
    {
        anyhow::ensure!(
            !response.ok
                || (bound.request_id == connection_nonce
                    && response.error.is_none()
                    && crate::store::json_hash(&response.result)? == bound.result_hash),
            STALE_CONTEXT
        );
    }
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
    if attribution
        .as_ref()
        .is_some_and(|delivery| delivery.decision.is_some())
        && frame.len() > RESPONSE_FRAME_BYTES
    {
        let (stale, _) = ContextDelivery::stale()?;
        return write_admitted(app, writer, connection_nonce, waiting, &stale, None).await;
    }
    let reservation = attribution.as_mut().and_then(|delivery| {
        let lesson = delivery.lesson.take()?;
        let page = if response.result["section"] == "lessons" {
            delivery.page.take()
        } else {
            None
        };
        let snapshot = ContextDelivery {
            page,
            ..delivery.clone()
        };
        Some((snapshot, lesson))
    });
    let mut receipt = if let Some((snapshot, lesson)) = reservation.filter(|_| {
        response.ok
            && (response.result["section"] == "lessons" || response.result.get("lessons").is_some())
    }) {
        anyhow::ensure!(
            lesson.request_id == connection_nonce,
            "lesson request identity changed"
        );
        let deadline = crate::ledger::lesson_deadline();
        let application = app.clone();
        let direct = response.result["section"] != "lessons";
        let original = Arc::new(std::mem::take(&mut response.result));
        let retained = Arc::clone(&original);
        let reserve = response_store(app, move |store| {
            if std::time::Instant::now() >= deadline {
                return Ok((None, Some("expired")));
            }
            let (context, stamp) = (snapshot.context.clone(), snapshot.stamp);
            {
                let db = match store.connection.try_lock() {
                    Ok(db) => db,
                    Err(std::sync::TryLockError::WouldBlock) => return Ok((None, Some("busy"))),
                    Err(std::sync::TryLockError::Poisoned(_)) => {
                        return Ok((None, Some("poisoned")))
                    }
                };
                if crate::ledger::memory_stamp(&db, history_scope(&context).0)? != stamp {
                    return Ok((None, Some("context_changed")));
                }
            }
            let mut revalidated = None;
            let receipt = crate::ledger::reserve_lesson_response(
                store,
                &context,
                &lesson,
                &frame,
                deadline,
                stamp,
                |current| {
                    revalidated = Some(false);
                    let decision = lesson.decision.as_ref().map(|frame| &frame.projection);
                    let input = agreed_input(
                        (snapshot.decision_input, snapshot.decision.as_deref()),
                        (lesson.decision_input, lesson.decision.as_deref()),
                    );
                    let peer_only = match input {
                        DecisionInput::Unknown => {
                            revalidated = None;
                            return Ok(false);
                        }
                        DecisionInput::Marked => false,
                        DecisionInput::Unmarked | DecisionInput::Excluded => {
                            let Ok(mut db) = store.connection.try_lock() else {
                                revalidated = None;
                                return Ok(false);
                            };
                            let (change, current) =
                                snapshot.recheck_after_commit(&mut db, &retained)?;
                            if !current || omits_lesson_after_local_write(direct, input, change) {
                                return Ok(false);
                            }
                            change == CommitChange::Peer
                        }
                    };
                    let (operation, mut base) = if direct {
                        let operation = RoleOperation::Context;
                        let base = if peer_only {
                            let mut base = retained.as_ref().clone();
                            let hints = base
                                .as_object_mut()
                                .and_then(|fields| fields.remove("lessons"));
                            if hints.is_none() {
                                return Ok(false);
                            }
                            base
                        } else {
                            application.context_base(&context, &operation, decision)?
                        };
                        (operation, base)
                    } else {
                        let Some((operation @ RoleOperation::ContextPage { .. }, original)) =
                            snapshot.page
                        else {
                            return Ok(false);
                        };
                        let base = if peer_only {
                            original.clone()
                        } else {
                            application.context_base(&context, &operation, decision)?
                        };
                        if (!peer_only && base != original)
                            || std::time::Instant::now() >= deadline
                            || !lesson_projection_matches(
                                &application,
                                &context,
                                original,
                                current,
                                &lesson,
                            )?
                        {
                            return Ok(false);
                        }
                        (operation, base)
                    };
                    if std::time::Instant::now() >= deadline {
                        return Ok(false);
                    }
                    let (result, selection) = application.finish_context(
                        &context,
                        &operation,
                        &mut base,
                        Some(current.clone()),
                    )?;
                    let revision_matches = if direct {
                        crate::store::json_hash(&result)? == lesson.projection_revision
                    } else {
                        result["revision"] == lesson.projection_revision
                    };
                    if selection.as_ref() != Some(&lesson.selection) || !revision_matches {
                        return Ok(false);
                    }
                    let rebuilt = RoleResponse {
                        ok: true,
                        result,
                        error: None,
                    };
                    let mut bytes = serde_json::to_vec(&rebuilt)?;
                    bytes.push(b'\n');
                    let matches = bytes == frame;
                    revalidated = Some(matches);
                    Ok(matches)
                },
            )?;
            let reason = match (&receipt, revalidated) {
                (Some(_), Some(true)) => Some("revalidated"),
                (Some(_), _) => None,
                (None, _) if std::time::Instant::now() >= deadline => Some("expired"),
                (None, Some(false)) => Some("context_changed"),
                (None, _) => Some("unavailable"),
            };
            Ok((receipt.map(|receipt| (frame, receipt)), reason))
        });
        let (reserved, reason) = match tokio::time::timeout_at(deadline.into(), reserve).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => (None, Some("operation_failed")),
            Err(_) => (None, Some("expired")),
        };
        response.result = Arc::unwrap_or_clone(original);
        if let Some(reason) = reason {
            crate::ledger::lesson_event("reserve", reason);
        }
        if let Some((bytes, receipt)) = reserved {
            frame = bytes;
            Some(receipt)
        } else {
            if response.result["section"] == "lessons" {
                response = RoleResponse {
                    ok: false,
                    result: serde_json::Value::Null,
                    error: Some(STALE_CONTEXT.into()),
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
    // A committed reservation already checked the connection change counter in
    // its transaction. A failed reservation gives no authority to send history.
    if receipt.is_none() && response.ok {
        if let Some(delivery) = attribution {
            let application = app.clone();
            (frame, receipt) = response_store(app, move |store| {
                delivery.admit(&application, store, response, frame)
            })
            .await?;
        }
    }
    write_admitted(app, writer, connection_nonce, waiting, &frame, receipt).await
}

async fn write_admitted(
    app: &Application,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    connection_nonce: &str,
    waiting: bool,
    frame: &[u8],
    receipt: Option<crate::ledger::ResponseReceipt>,
) -> Result<()> {
    use crate::ledger::ResponseReceipt;
    if let Some(ResponseReceipt::Decision(pending) | ResponseReceipt::Lesson(_, Some(pending))) =
        &receipt
    {
        anyhow::ensure!(pending.matches(connection_nonce, frame), STALE_CONTEXT);
    }
    let lesson = matches!(&receipt, Some(ResponseReceipt::Lesson(..)));
    let write_result = async {
        writer.write_all(frame).await?;
        writer.flush().await
    }
    .await;
    if let Err(error) = write_result {
        if lesson {
            crate::ledger::lesson_event("delivery", "flush_unknown");
        }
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
            crate::ledger::confirm_response(store, receipt)
        })
        .await
        .inspect_err(|_| {
            if lesson {
                crate::ledger::lesson_event("delivery", "confirmation_error");
            }
        })?;
    } else if !waiting {
        let nonce = connection_nonce.to_owned();
        response_store(app, move |store| {
            crate::permissions::mark_response_delivered(store, &nonce)
        })
        .await?;
    }
    Ok(())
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
) -> Result<serde_json::Value> {
    match request.operation {
        RoleOperation::McpToolsListed | RoleOperation::AgyToolsListed { .. } => Ok(serde_json::Value::Null),
        RoleOperation::ContextRole => Ok(serde_json::json!("single_agent")),
        RoleOperation::CodexPolicyMismatch { mismatch } => {
            response_store(app, move |store| {
                store.record_codex_writer_mismatch(&context, &provenance, mismatch)
            }).await?;
            Ok(serde_json::Value::Null)
        }
        RoleOperation::Report { report } => {
            response_store(app, move |store| store.save_single_agent_result(&context, &report)).await
        }
        RoleOperation::Hook { envelope } => {
            app.store
                .save_single_agent_hook_event(&context, &envelope, &provenance)
        }
        RoleOperation::PermissionRequest { .. } => bail!("permission connection required"),
        _ => bail!("A Single agent can only read its context, report its result and send its native hooks and permission requests through the role channel"),
    }
}

struct DispatchResult {
    result: serde_json::Value,
    attribution: Option<ContextDelivery>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct TaskState {
    version: i64,
    lifecycle: String,
    attention: String,
}

impl TaskState {
    fn from_projection(base: &serde_json::Value) -> Option<Self> {
        Self::deserialize(&base["task"]).ok()
    }

    fn read_in(db: &rusqlite::Connection, project: &str, task: &str) -> Result<Option<Self>> {
        Ok(db
            .query_row(
                "SELECT version,lifecycle,attention FROM tasks WHERE id=?1 AND project_id=?2",
                [task, project],
                |row| {
                    Ok(Self {
                        version: row.get(0)?,
                        lifecycle: row.get(1)?,
                        attention: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommitChange {
    Unchanged,
    Peer,
    Local,
    LocalAndPeer,
}

impl CommitChange {
    fn between(before: (u64, i64), after: (u64, i64)) -> Self {
        match (after.0 != before.0, after.1 != before.1) {
            (false, false) => Self::Unchanged,
            (false, true) => Self::Peer,
            (true, false) => Self::Local,
            (true, true) => Self::LocalAndPeer,
        }
    }
}

type DecisionCopy<'a> = (DecisionInput, Option<&'a crate::knowledge::delivery::Frame>);

fn agreed_input(delivery: DecisionCopy, lesson: DecisionCopy) -> DecisionInput {
    let framed = |(input, frame): DecisionCopy| (input, frame.map(|f| f.projection.input()));
    agreed_copies(framed(delivery), framed(lesson))
}

// A copy counts only when its typed input matches the frame it holds.
fn agreed_copies(
    delivery: (DecisionInput, Option<DecisionInput>),
    lesson: (DecisionInput, Option<DecisionInput>),
) -> DecisionInput {
    let supported = match delivery {
        (DecisionInput::Unmarked, None) => true,
        (input @ (DecisionInput::Excluded | DecisionInput::Marked), Some(frame)) => input == frame,
        _ => false,
    };
    if supported && delivery == lesson {
        delivery.0
    } else {
        DecisionInput::Unknown
    }
}

fn omits_lesson_after_local_write(
    direct: bool,
    input: DecisionInput,
    change: CommitChange,
) -> bool {
    direct
        && input == DecisionInput::Unmarked
        && matches!(change, CommitChange::Local | CommitChange::LocalAndPeer)
}

#[derive(Clone)]
struct ContextDelivery {
    context: ExecutionContext,
    stamp: crate::ledger::MemoryStamp,
    projection_changes: (u64, i64),
    // Missing evidence refuses an ordinary TRIP reply only after another commit.
    task_state: Option<TaskState>,
    decision_input: DecisionInput,
    decision: Option<Arc<crate::knowledge::delivery::Frame>>,
    lesson: Option<crate::ledger::LessonResponse>,
    page: Option<(RoleOperation, serde_json::Value)>,
}

fn history_scope(context: &ExecutionContext) -> (&str, &str, &str, bool) {
    match context {
        ExecutionContext::Trip(c) => (&c.project_id, &c.task_id, &c.attempt_id, true),
        ExecutionContext::SingleAgent(c) => (&c.project_id, &c.task_id, &c.attempt_id, false),
    }
}

fn refresh_history(
    db: &rusqlite::Connection,
    context: &ExecutionContext,
    base: &mut serde_json::Value,
) -> Result<()> {
    let (project, task, attempt, paged) = history_scope(context);
    base["project_ledger"] = crate::ledger::role_projection(db, project, task, attempt, paged)?
        .context("Project history is unavailable for this role")?;
    if !crate::ledger::memory_enabled(db, project)? {
        let key = if paged { "commands" } else { "result_outcomes" };
        if let Some(commands) = base.get_mut(key).and_then(serde_json::Value::as_object_mut) {
            commands.remove("optional_lesson");
        }
    }
    Ok(())
}

impl ContextDelivery {
    fn task_unchanged_in(&self, db: &rusqlite::Connection) -> Result<bool> {
        let ExecutionContext::Trip(actor) = &self.context else {
            return Ok(true);
        };
        let current = TaskState::read_in(db, &actor.project_id, &actor.task_id)?;
        Ok(current.is_some() && current == self.task_state)
    }

    // Only a peer-only change is checked here. Every other change needs its own route.
    fn recheck_after_commit(
        &self,
        db: &mut rusqlite::Connection,
        result: &serde_json::Value,
    ) -> Result<(CommitChange, bool)> {
        let tx = db.transaction()?;
        let change =
            CommitChange::between(self.projection_changes, crate::ledger::read_version(&tx)?);
        let current = change != CommitChange::Peer
            || (self.task_unchanged_in(&tx)? && self.history_visible_in(&tx, result)?);
        Ok((change, current))
    }

    fn history_visible_in(
        &self,
        db: &rusqlite::Connection,
        result: &serde_json::Value,
    ) -> Result<bool> {
        let (project, task, attempt, paged) = history_scope(&self.context);
        let base = self.page.as_ref().map_or(result, |(_, base)| base);
        if base["project_ledger"].get("cited").is_some()
            && crate::ledger::role_projection(db, project, task, attempt, paged)?.as_ref()
                != Some(&base["project_ledger"])
        {
            return Ok(false);
        }
        if result["section"] == "ledger" {
            let Some((RoleOperation::ContextPage { cursor }, _)) = &self.page else {
                return Ok(false);
            };
            let query = RoleContextCursor::parse(cursor)?;
            return Ok(crate::ledger::role_search(db, project, attempt, base, &query)? == *result);
        }
        Ok(true)
    }

    fn admit_decision(
        &self,
        app: &Application,
        store: &crate::store::Store,
        bound: &crate::knowledge::delivery::Frame,
        result: &serde_json::Value,
        frame: &[u8],
    ) -> Result<Option<crate::ledger::ResponseReceipt>> {
        let changes = crate::ledger::read_version(&*store.lock()?)?;
        if changes != self.projection_changes {
            let direct = RoleOperation::Context;
            let (operation, original) = self
                .page
                .as_ref()
                .map_or((&direct, result), |(op, base)| (op, base));
            let base = app.context_base(&self.context, operation, Some(&bound.projection))?;
            anyhow::ensure!(base == *original, STALE_CONTEXT);
        }
        // A stripped direct response has a different revision and frame digest.
        let revision = self
            .page
            .is_none()
            .then(|| crate::store::json_hash(result))
            .transpose()?;
        let transport = crate::knowledge::receipts::Transport::from_result(result, revision)?;
        let digest = crate::knowledge::receipts::frame_digest(frame);
        let mut db = store.lock()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        anyhow::ensure!(
            crate::ledger::read_version(&tx)? == changes
                && crate::ledger::memory_stamp(&tx, history_scope(&self.context).0)? == self.stamp
                && self.history_visible_in(&tx, result)?,
            STALE_CONTEXT
        );
        let pending = bound.projection.reserve_in(
            &tx,
            &self.context,
            transport.as_ref(),
            &bound.request_id,
            &digest,
        )?;
        bound.projection.check_age()?;
        tx.commit()?;
        Ok(pending.map(crate::ledger::ResponseReceipt::Decision))
    }

    fn admit(
        self,
        app: &Application,
        store: &crate::store::Store,
        mut response: RoleResponse,
        frame: Vec<u8>,
    ) -> Result<(Vec<u8>, Option<crate::ledger::ResponseReceipt>)> {
        let marked = self
            .decision
            .as_ref()
            .filter(|bound| bound.projection.input() == DecisionInput::Marked);
        if let Some(bound) = marked {
            return match self.admit_decision(app, store, bound, &response.result, &frame) {
                Ok(receipt) => Ok((frame, receipt)),
                Err(_) => Self::stale(),
            };
        }
        let project = history_scope(&self.context).0;
        let (stamp, changes) = {
            let mut db = store.lock()?;
            let tx = db.transaction()?;
            let changes = crate::ledger::read_version(&tx)?;
            if changes != self.projection_changes && !self.task_unchanged_in(&tx)? {
                return Self::stale();
            }
            if let Some(excluded) = &self.decision {
                if excluded.projection.validate_in(&tx, &self.context).is_err() {
                    return Self::stale();
                }
            }
            let current = crate::ledger::memory_stamp(&tx, project)?;
            if current == self.stamp {
                return if self.history_visible_in(&tx, &response.result)? {
                    Ok((frame, None))
                } else {
                    Self::stale()
                };
            }
            (current, changes)
        };
        let (operation, mut base) = match self.page {
            Some((operation, projection)) => (Some(operation), projection),
            None => (None, response.result),
        };
        refresh_history(&*store.lock()?, &self.context, &mut base)?;
        // Retry once without optional hints. A changed citation can invalidate
        // a page cursor even when the requested section itself is unchanged.
        let rebuilt = match operation {
            Some(operation) => app
                .finish_context(&self.context, &operation, &mut base, None)
                .map(|(page, _)| page),
            None => Ok(base),
        };
        if let Ok(result) = rebuilt {
            response.result = result;
            let mut bytes = serde_json::to_vec(&response)?;
            bytes.push(b'\n');
            let db = store.lock()?;
            if bytes.len() <= RESPONSE_FRAME_BYTES
                && crate::ledger::memory_stamp(&db, project)? == stamp
                && crate::ledger::read_version(&db)? == changes
            {
                return Ok((bytes, None));
            }
        }
        Self::stale()
    }

    fn stale() -> Result<(Vec<u8>, Option<crate::ledger::ResponseReceipt>)> {
        let mut bytes = serde_json::to_vec(&RoleResponse {
            ok: false,
            result: serde_json::Value::Null,
            error: Some(STALE_CONTEXT.into()),
        })?;
        bytes.push(b'\n');
        Ok((bytes, None))
    }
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
    let (mut base, context, operation, projection_changes, stamp, decision_input, decision) =
        response_store(app, move |store| {
            let (decision_input, decision) =
                crate::knowledge::delivery::prepare_input(store, &context)?;
            // Both context builders lock internally. If the connection changed
            // across that read, repeat the history projection under the stamp lock.
            let projection_changes = crate::ledger::read_version(&*store.lock()?)?;
            let mut base = application.context_base(&context, &operation, decision.as_ref())?;
            if let Some(projection) = &decision {
                let expected = projection.block_for(history_scope(&context).2)?;
                anyhow::ensure!(
                    base["task"]["knowledge"].as_str() == expected.as_deref(),
                    STALE_CONTEXT
                );
            }
            let stamp = if base.get("project_ledger").is_some() || decision.is_some() {
                let db = store.lock()?;
                if crate::ledger::read_version(&db)? != projection_changes
                    && base.get("project_ledger").is_some()
                {
                    refresh_history(&db, &context, &mut base)?;
                }
                Some(crate::ledger::memory_stamp(&db, history_scope(&context).0)?)
            } else {
                None
            };
            Ok((
                base,
                context,
                operation,
                projection_changes,
                stamp,
                decision_input,
                decision,
            ))
        })
        .await?;
    let recall = if base.get("project_ledger").is_some() && operation.wants_lessons()? {
        let actor = context.clone();
        let paged = !matches!(operation, RoleOperation::Context);
        let deadline = crate::ledger::lesson_deadline();
        let read = response_store(app, move |store| {
            Ok(if paged {
                crate::ledger::recall_paged_lessons(store, &actor, deadline, std::thread::sleep)
            } else {
                crate::ledger::recall_lessons(store, &actor, deadline)
            })
        });
        let stage = if paged { "paged" } else { "immediate" };
        match tokio::time::timeout_at(deadline.into(), read).await {
            Ok(result) => result.inspect_err(|_| {
                crate::ledger::lesson_event(stage, "read_error");
            })?,
            Err(_) => {
                crate::ledger::lesson_event(stage, "outer_timeout");
                None
            }
        }
    } else {
        None
    };
    let application = app.clone();
    let request_id = connection_nonce.to_owned();
    response_store(app, move |_| {
        let recalled = recall.is_some();
        let task_state = TaskState::from_projection(&base);
        let (result, selection) =
            application.finish_context(&context, &operation, &mut base, recall)?;
        if recalled
            && result["section"] == "index"
            && result["page"] == 0
            && !result["entries"]
                .as_array()
                .is_some_and(|entries| entries.iter().any(|entry| entry["name"] == "lessons"))
        {
            crate::ledger::lesson_event("paged", "index_omission");
        }
        let decision = if let Some(projection) = decision {
            let result_hash = crate::store::json_hash(&result)?;
            let revision = matches!(operation, RoleOperation::Context).then(|| result_hash.clone());
            Some(Arc::new(crate::knowledge::delivery::Frame {
                projection,
                request_id: request_id.clone(),
                result_hash,
                transport: crate::knowledge::receipts::Transport::from_result(&result, revision)?,
            }))
        } else {
            None
        };
        let lesson = if let Some(selection) = selection {
            let projection_revision = match operation {
                RoleOperation::Context => match &decision {
                    Some(bound) => bound.result_hash.clone(),
                    None => crate::store::json_hash(&result)?,
                },
                _ => result["revision"]
                    .as_str()
                    .context("missing lesson page revision")?
                    .to_owned(),
            };
            Some(crate::ledger::LessonResponse {
                request_id,
                projection_revision,
                projection_changes,
                decision_input,
                decision: decision.clone(),
                selection,
            })
        } else {
            None
        };
        Ok(DispatchResult {
            result,
            attribution: stamp.map(|stamp| ContextDelivery {
                context,
                stamp,
                decision_input,
                decision,
                projection_changes,
                task_state,
                lesson,
                page: (!matches!(operation, RoleOperation::Context)).then_some((operation, base)),
            }),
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
    let attempt = history_scope(&context).2.to_owned();
    let operation = request.operation;
    request.operation = response_store(app, move |store| {
        let db = store.lock()?;
        if crate::workspace::setup::has_private_files(&db, &attempt)? {
            crate::workspace::setup::exclusions(&db, &attempt)?
                .check_value(&serde_json::to_value(&operation)?)?;
        }
        Ok(operation)
    })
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
            return dispatch_single_agent(request, app, context, provenance)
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
            let app = app.clone();
            let permit = Arc::clone(&app.blocking_operations).acquire_owned().await?;
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if let Some(notice) = app.store.claim_codex_manager_notice(&context)? {
                    return Ok(serde_json::Value::String(notice));
                }
                if !app.dispatch_enabled() || app.is_draining() {
                    return Ok(serde_json::Value::Null);
                }
                let Some(scope) = app.mobile.guidance_scope(&context.project_id)? else {
                    return Ok(serde_json::Value::Null);
                };
                Ok(serde_json::json!(app.store.claim_phone_reply(
                    &context,
                    &scope,
                    app.service_boot_id(),
                    &app.supervisor.process_snapshot()?,
                )?))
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
        RoleOperation::CodexPolicyMismatch { mismatch } => {
            response_store(app, move |store| {
                store.record_codex_policy_mismatch(&context, &provenance, mismatch)
            })
            .await?;
            Ok(serde_json::Value::Null)
        }
        RoleOperation::Context
        | RoleOperation::ContextIndex
        | RoleOperation::ContextPage { .. } => bail!("context operation already dispatched"),
        RoleOperation::Report { report } => {
            response_store(app, move |store| store.save_role_result(&context, &report)).await
        }
        RoleOperation::Hook { envelope } => {
            app.store.save_hook_event(&context, &envelope, &provenance)
        }
        RoleOperation::PermissionRequest { .. } => bail!("permission connection required"),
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
    let frame = RoleFrame {
        generation: crate::protocol::GENERATION,
        request,
    };
    stream.write_all(&serde_json::to_vec(&frame)?).await?;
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
mod decision_tests;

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
        let root =
            std::env::temp_dir().join(format!("agentpane-role-admission-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let app = Application::new(paths, store, std::env::current_exe().unwrap()).unwrap();
        (root, app)
    }

    pub(super) async fn context_frame(
        app: &Application,
        nonce: &str,
        result: serde_json::Value,
        delivery: ContextDelivery,
    ) -> Result<RoleResponse> {
        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        let response = RoleResponse {
            ok: true,
            result,
            error: None,
        };
        let mut client = BufReader::new(client);
        let mut line = String::new();
        // A frame can exceed the socket buffer, so read while the reply is written.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::try_join!(
                send_response(app, &mut writer, nonce, false, response, Some(delivery)),
                async { Ok::<_, anyhow::Error>(client.read_line(&mut line).await?) },
            )
        })
        .await??;
        Ok(serde_json::from_str(&line)?)
    }

    pub(super) fn lesson_fixture() -> Result<(
        std::path::PathBuf,
        Application,
        ExecutionContext,
        crate::ledger::LessonRecall,
    )> {
        lesson_receiver("in_progress", crate::domain::RoleKind::CodeReviewer)
    }

    pub(super) fn lesson_receiver(
        lifecycle: &str,
        role: crate::domain::RoleKind,
    ) -> Result<(
        std::path::PathBuf,
        Application,
        ExecutionContext,
        crate::ledger::LessonRecall,
    )> {
        use crate::domain::{Provider, RoleContext};

        let (root, app) = test_application();
        let context = ExecutionContext::Trip(RoleContext {
            project_id: "p".into(),
            task_id: "t".into(),
            attempt_id: "a".into(),
            role_generation_id: "g".into(),
            session_id: "s".into(),
            credential_id: "c".into(),
            transcript_epoch: "epoch".into(),
            role,
            provider: Provider::Codex,
            configuration_revision: 1,
            lane_id: "default".into(),
            permissions: vec![],
        });
        {
            let db = app.store.lock()?;
            db.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
                 VALUES('p','Project','/unavailable','repo','base','now','now');"
            )?;
            db.execute(
                "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                 VALUES('t','p','Readiness',?1,'now','now')",
                [lifecycle],
            )?;
            db.execute_batch(
                "INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
                 VALUES('a','t','ctx','planning','base',1,'running','now','now');
                 INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,policy_json,state,created_at,updated_at)
                 VALUES('w','a','repo','/unavailable','base','base','{}','ready','now','now');"
            )?;
            db.execute(
                "INSERT INTO role_generations(id,attempt_id,role,provider,generation,config_revision,status,authority_generation,created_at,updated_at)
                 VALUES('g','a',?1,'codex',1,1,'running','auth','now','now')",
                [role.to_string()],
            )?;
            db.execute_batch(
                "INSERT INTO sessions(id,role_generation_id,provider,status,launch_config_json,executable_version,transcript_epoch,created_at,updated_at)
                 VALUES('s','g','codex','running','{}','1','epoch','now','now');
                 INSERT INTO role_credentials(id,role_generation_id,token_hash,permissions_json,created_at)
                 VALUES('c','g','synthetic',json_array('read_context'),'now');"
            )?;
        }
        let recall = crate::ledger::seed_lesson_selection(&app.store, &root, &context)?;
        Ok((root, app, context, recall))
    }

    pub(super) fn activate_lesson_project(app: &Application) -> Result<()> {
        app.store.lock()?.execute_batch(
            r#"INSERT INTO trip_config_revisions(id,project_id,revision,state,config_json,adapters_json,
                 preflight_json,verification_json,source_hash,overlay_hash,configuration_hash,created_at,activated_at)
               VALUES('cfg','p',1,'activated','{"testing":{"coverage":"moderate"},"guidance":[],"documentation":{}}',
                 '{}','[]','{}','src','overlay','config','now','now');
               INSERT INTO trip_project_state(project_id,readiness,reason,detected_installation,active_config_revision_id,updated_at)
               VALUES('p','ready','fixture','compatible','cfg','now');"#,
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn agy_explorer_first_index_includes_lesson_cursor() -> Result<()> {
        use crate::domain::{Provider, RoleKind};

        let (root, app, mut context, _) = lesson_fixture()?;
        activate_lesson_project(&app)?;
        let ExecutionContext::Trip(actor) = &mut context else {
            anyhow::bail!("expected TRIP fixture");
        };
        actor.role = RoleKind::Explorer;
        actor.provider = Provider::Agy;
        actor.permissions = vec!["read_context".into()];
        app.store.lock()?.execute_batch(
            "UPDATE role_generations SET role='explorer',provider='agy' WHERE id='g';
             UPDATE sessions SET provider='agy' WHERE id='s';",
        )?;
        let index = dispatch_context(&app, context, RoleOperation::ContextIndex, "index").await?;
        assert_eq!(index.result["page"], 0);
        let entries = index.result["entries"]
            .as_array()
            .context("context index")?;
        assert!(entries
            .iter()
            .any(|entry| entry["name"] == "lessons" && entry["first"].is_string()));
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn lesson_page_survives_unrelated_writes_but_rejects_task_changes() -> Result<()> {
        use sha2::{Digest, Sha256};

        let (root, app, context, recall) = lesson_fixture()?;
        activate_lesson_project(&app)?;
        let index =
            dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "index").await?;
        let cursor = index.result["entries"]
            .as_array()
            .context("context index")?
            .iter()
            .find(|entry| entry["name"] == "lessons")
            .and_then(|entry| entry["first"].as_str())
            .context("lesson cursor")?;
        let mut operation = RoleOperation::ContextPage {
            cursor: cursor.into(),
        };
        let peer = app.store.admission_connection()?;
        for nonce in ["first", "second", "peer", "changed", "peer-changed"] {
            if nonce == "peer-changed" {
                let fresh =
                    dispatch_context(&app, context.clone(), RoleOperation::ContextIndex, "fresh")
                        .await?;
                operation =
                    super::decision_tests::section_page(&app, &context, fresh.result, "lessons")
                        .await?;
            }
            let page = dispatch_context(&app, context.clone(), operation.clone(), nonce).await?;
            assert_eq!(page.result["section"], "lessons");
            let delivery = page.attribution.context("page attribution")?;
            let lesson = delivery.lesson.as_ref().context("lesson selection")?;
            let fence = lesson.projection_changes;
            if nonce == "first" {
                let (_, base) = delivery.page.as_ref().context("retained projection")?;
                let matches = |candidate: &crate::ledger::LessonRecall| {
                    lesson_projection_matches(&app, &context, base.clone(), candidate, lesson)
                };
                let mut revised = recall.clone();
                revised.hints[0]["evidence"]["run_id"] = "different".into();
                assert!(!matches(&revised)?);

                let mut grown = recall.clone();
                let mut second = recall.selection.references[0].clone();
                second.entry_id = "second".into();
                grown.hints.push(serde_json::json!({
                    "reference":second.entry_id,"revision":second.revision,"reason":"Same file path"
                }));
                grown.selection.references.push(second);
                assert!(!matches(&grown)?);
                grown.hints[1]["observation"] = "x".repeat(2049).into();
                assert!(matches(&grown)?);
            }
            let response = RoleResponse {
                ok: true,
                result: page.result,
                error: None,
            };
            let mut expected = serde_json::to_vec(&response)?;
            expected.push(b'\n');
            {
                let db = app.store.lock()?;
                assert_eq!(crate::ledger::read_version(&db)?, fence);
                let external = nonce.starts_with("peer");
                let writer = if external { &peer } else { &*db };
                if nonce.ends_with("changed") {
                    writer.execute("UPDATE tasks SET version=version+1 WHERE id='t'", [])?;
                } else {
                    writer.execute("UPDATE projects SET updated_at=?1 WHERE id='p'", [nonce])?;
                }
                assert_eq!(db.total_changes() == fence.0, external);
                assert_ne!(crate::ledger::read_version(&db)?, fence);
            }
            let (server, client) = UnixStream::pair()?;
            let (_, mut writer) = server.into_split();
            send_response(&app, &mut writer, nonce, false, response, Some(delivery)).await?;
            let mut frame = Vec::new();
            BufReader::new(client).read_until(b'\n', &mut frame).await?;
            let (count, digest): (i64, Option<String>) = app.store.lock()?.query_row(
                "SELECT count(*),max(CASE WHEN served_at IS NOT NULL THEN response_digest END)
                 FROM lesson_receipts WHERE request_id=?1",
                [nonce],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if nonce.ends_with("changed") {
                let refusal: RoleResponse = serde_json::from_slice(&frame)?;
                assert!(!refusal.ok && refusal.result.is_null());
                assert!(refusal.error.unwrap().contains("stale"));
                assert_eq!(count, 0);
            } else {
                assert_eq!(frame, expected);
                assert_eq!(count, 1);
                assert_eq!(digest, Some(hex::encode(Sha256::digest(&frame))));
            }
        }
        drop(peer);
        drop(app);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn lesson_receipt_tracks_the_flushed_frame_and_leaves_failed_delivery_unknown(
    ) -> Result<()> {
        use crate::ledger::LessonResponse;
        use serde_json::json;
        use sha2::{Digest, Sha256};

        let (root, app, context, recall) = lesson_fixture()?;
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
            "repair_cycles",
            "final_repair_recheck",
            "manager_feedback",
            "manager_feedback_blocker",
        ] {
            base[name] = json!(name);
        }
        let (index, index_selection) = app.finish_context(
            &context,
            &RoleOperation::ContextIndex,
            &mut base,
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
                &mut base,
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
                    &mut base,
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
                    &mut base,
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
        let (history, _) = app.finish_context(&context, &search, &mut base, None)?;
        assert_eq!(history["section"], "ledger");
        assert_eq!(
            app.finish_context(&context, &search, &mut base, Some(recall.clone()))?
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
            app.finish_context(&context, &operation, &mut base, Some(recall.clone()))?;
        assert_ne!(result["revision"], index["revision"]);
        assert_eq!(
            RoleContextCursor::parse(entry["first"].as_str().unwrap())?.revision,
            &result["revision"].as_str().unwrap()[..32]
        );
        let mut revised = recall.clone();
        revised.hints[0]["observation"] = json!("The observation changed.");
        assert!(app
            .finish_context(&context, &operation, &mut base, Some(revised))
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
                .finish_context(&context, request, &mut changed, Some(recall.clone()))
                .unwrap_err()
                .to_string()
                .contains("stale"));
        }
        assert!(app
            .finish_context(&context, &operation, &mut base, None)
            .unwrap_err()
            .to_string()
            .contains("stale"));
        let selection = selection.unwrap();
        let revision = result["revision"].as_str().unwrap().to_owned();
        let attribution = |request: &str| {
            let db = app.store.lock().unwrap();
            Some(ContextDelivery {
                context: context.clone(),
                stamp: crate::ledger::memory_stamp(&db, "p").unwrap(),
                projection_changes: crate::ledger::read_version(&db).unwrap(),
                task_state: TaskState::read_in(&db, "p", "t").unwrap(),
                decision_input: DecisionInput::Unmarked,
                decision: None,
                page: None,
                lesson: Some(LessonResponse {
                    request_id: request.into(),
                    projection_revision: revision.clone(),
                    projection_changes: crate::ledger::read_version(&db).unwrap(),
                    decision_input: DecisionInput::Unmarked,
                    decision: None,
                    selection: selection.clone(),
                }),
            })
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
                role,provider,json(references_json),projection_revision,response_digest,json(reasons_json))
             FROM lesson_receipts WHERE request_id='served' AND served_at IS NOT NULL",
            [], |r| r.get(0))?;
        let hint = &content[0];
        assert!(hint.get("root_id").is_none());
        assert!(received.result.get("projection_changes").is_none());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt)?,
            json!([
                "p","t","a","g","s","epoch","code_reviewer","codex",
                [{"entry_id":hint["reference"],"revision":hint["revision"],"apply_id":null,
                  "root_id":selection.references[0].root_id}],
                received.result["revision"],hex::encode(Sha256::digest(&frame)),["path"]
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
            &mut base.clone(),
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
        let mut stale = attribution("direct").unwrap();
        stale.lesson.as_mut().unwrap().selection.memory_revision = "superseded".into();
        send_response(
            &app,
            &mut writer,
            "direct",
            false,
            direct.clone(),
            Some(stale),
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
            page.clone(),
            attribution("failed"),
        )
        .await
        .unwrap_err();
        assert!(error.is::<std::io::Error>());
        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        let scope = index["scope"].as_str().context("index scope")?.to_owned();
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

        let change = |revision: i64, change: serde_json::Value| {
            crate::ledger::change_memory(
                &app.store,
                &serde_json::from_value(json!({
                    "project_id":"p", "operation_id":uuid::Uuid::new_v4().to_string(),
                    "revision":revision, "change":change
                }))?,
            )
        };
        let entry = &selection.references[0].entry_id;
        let history = crate::ledger::lessons(
            &app.store,
            serde_json::from_value(json!({"project_id":"p","task_id":"t","view":"context"}))?,
        )?;
        let served = history["items"]
            .as_array()
            .context("receipt history")?
            .iter()
            .find(|row| row["served_at"].is_string())
            .context("confirmed receipt")?;
        let source = &served["items"][0];
        assert_eq!(served["session_id"], "s");
        assert_eq!(source["entry_id"], entry.as_str());
        assert_eq!(source["reason"], "path");
        assert_eq!(source["revision"], hint["revision"]);

        let mut guided = base.clone();
        {
            let db = app.store.lock()?;
            refresh_history(&db, &context, &mut guided)?;
        }
        guided["commands"] = json!({"report":"required"});
        let required_revision = crate::store::json_hash(&guided)?;
        let lookup = RoleOperation::ContextPage {
            cursor: format!("v1:ledger:0:{}:{scope}:{entry}", &required_revision[..32]),
        };
        let (visible, _) = app.finish_context(&context, &lookup, &mut guided, None)?;
        assert_eq!(visible["entry"]["text"], "Reviewed readiness");
        let mut before_search = attribution("switch-search").unwrap();
        before_search.lesson = None;
        before_search.page = Some((lookup, guided.clone()));
        let mut before_direct = attribution("switch-direct").unwrap();
        before_direct.lesson = None;
        let mut direct_projection = guided.clone();
        direct_projection["commands"]["optional_lesson"] = json!(crate::domain::CODE_REVIEW_LESSON);

        let report = json!({"report":"required".repeat(600)});
        let commands = |enabled: bool| -> Result<_> {
            let mut projection = guided.clone();
            projection["commands"] = report.clone();
            let (mut index, _) = app.finish_context(
                &context,
                &RoleOperation::ContextIndex,
                &mut projection,
                None,
            )?;
            assert!(serde_json::to_vec(&index)?.len() < 4096);
            assert_eq!(
                index
                    .as_object_mut()
                    .context("index")?
                    .remove("optional_lesson"),
                enabled.then(|| json!(crate::domain::CODE_REVIEW_LESSON))
            );
            let entry = index["entries"]
                .as_array()
                .context("index entries")?
                .iter()
                .find(|entry| entry["name"] == "commands")
                .context("commands entry")?;
            assert_eq!(entry["pages"], 2);
            let first = RoleOperation::ContextPage {
                cursor: entry["first"].as_str().context("commands cursor")?.into(),
            };
            let (page, _) = app.finish_context(&context, &first, &mut projection, None)?;
            let mut delivery = attribution("commands").context("delivery")?;
            delivery.lesson = None;
            delivery.page = Some((first, projection));
            Ok((index, page, delivery))
        };
        let (enabled_index, enabled_page, before_off) = commands(true)?;

        // Admission wins this race. The later toggle cannot retract the frame.
        let pending = attribution("in-flight").unwrap();
        let receipt = crate::ledger::reserve_lesson_response(
            &app.store,
            &context,
            &pending.lesson.unwrap(),
            &frame,
            crate::ledger::lesson_deadline(),
            pending.stamp,
            |_| Ok(false),
        )?
        .context("in-flight reservation")?;
        let before_toggle = attribution("toggle").unwrap();
        change(0, json!({"action":"set_enabled","enabled":false}))?;
        let (disabled_index, disabled_page, before_on) = commands(false)?;
        assert_eq!(enabled_index, disabled_index);
        assert_eq!(enabled_page, disabled_page);
        let admitted =
            context_frame(&app, "commands-off", enabled_page.clone(), before_off).await?;
        assert!(admitted.ok);
        assert_eq!(admitted.result, disabled_page);
        let required =
            context_frame(&app, "switch-direct", direct_projection, before_direct).await?;
        assert!(required.ok);
        assert_eq!(required.result["commands"], json!({"report":"required"}));
        let searched = context_frame(&app, "switch-search", visible.clone(), before_search).await?;
        assert!(searched.ok);
        assert_eq!(searched.result, visible);
        let (server, client) = UnixStream::pair()?;
        let (_, mut writer) = server.into_split();
        write_admitted(&app, &mut writer, "in-flight", false, &frame, Some(receipt)).await?;
        let mut delivered = Vec::new();
        BufReader::new(client)
            .read_until(b'\n', &mut delivered)
            .await?;
        assert_eq!(delivered, frame);
        change(1, json!({"action":"set_enabled","enabled":true}))?;
        let (restored_index, restored_page, _) = commands(true)?;
        assert_eq!(disabled_index, restored_index);
        let admitted = context_frame(&app, "commands-on", disabled_page, before_on).await?;
        assert!(admitted.ok);
        assert_eq!(admitted.result, restored_page);
        let continuation = RoleOperation::ContextPage {
            cursor: admitted.result["next"]
                .as_str()
                .context("commands continuation")?
                .into(),
        };
        guided["commands"] = report.clone();
        let (last, _) = app.finish_context(&context, &continuation, &mut guided, None)?;
        let reconstructed = enabled_page["chunk"]
            .as_str()
            .context("first chunk")?
            .to_owned()
            + last["chunk"].as_str().context("last chunk")?;
        assert_eq!(reconstructed, serde_json::to_string(&report)?);
        let rejected = context_frame(&app, "toggle", page.result, before_toggle).await?;
        assert!(!rejected.ok);
        assert!(crate::ledger::recall_lessons(
            &app.store,
            &context,
            crate::ledger::lesson_deadline()
        )
        .is_none());

        let mut cited = direct.result;
        {
            let db = app.store.lock()?;
            db.execute(
                "UPDATE tasks SET description=?1 WHERE id='t'",
                [format!("[Project ledger {entry}]")],
            )?;
            refresh_history(&db, &context, &mut cited)?;
        }
        assert_eq!(
            cited["project_ledger"]["cited"]["text"],
            "Reviewed readiness"
        );
        let mut search_base = base.clone();
        search_base["project_ledger"] = cited["project_ledger"].clone();
        let revision = crate::store::json_hash(&search_base)?;
        let lookup = RoleOperation::ContextPage {
            cursor: format!("v1:ledger:0:{}:{scope}:{entry}", &revision[..32]),
        };
        let (found, _) = app.finish_context(&context, &lookup, &mut search_base, None)?;
        assert_eq!(found["entry"]["text"], "Reviewed readiness");
        let mut search_delivery = attribution("search").unwrap();
        search_delivery.lesson = None;
        search_delivery.page = Some((lookup, search_base));
        let stale = attribution("withdrawn").unwrap();
        change(
            2,
            json!({"action":"stop","targets":[{"entry_id":entry,"fingerprint":source["fingerprint"]}]}),
        )?;
        let fallback = context_frame(&app, "withdrawn", cited, stale).await?;
        assert!(fallback.ok);
        assert_eq!(fallback.result["task"], base["task"]);
        assert_eq!(
            fallback.result["project_ledger"]["cited"],
            json!({"id":entry,"withheld":true})
        );
        assert!(fallback.result.get("lessons").is_none());
        let history = context_frame(&app, "search", found, search_delivery).await?;
        assert!(!history.ok);
        assert!(history.result.is_null());
        let revision = crate::store::json_hash(&fallback.result)?;
        let retry = RoleOperation::ContextPage {
            cursor: format!("v1:ledger:0:{}:{scope}:{entry}", &revision[..32]),
        };
        let mut refreshed = fallback.result;
        let (hidden, _) = app.finish_context(&context, &retry, &mut refreshed, None)?;
        assert!(hidden["entry"].is_null());
        let counts: (i64, i64) = app.store.lock()?.query_row(
            "SELECT count(*),sum(request_id='in-flight' AND served_at IS NOT NULL) FROM lesson_receipts",
            [], |r| Ok((r.get(0)?, r.get(1)?)))?;
        assert_eq!(counts, (4, 1));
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
    async fn role_protocol_rejects_unversioned_and_wrong_generation_before_admission() -> Result<()>
    {
        let (root, app) = test_application();
        let socket = app.paths.role_socket.clone();
        let listener = bind(&app)?;
        let (stop_tx, stop) = watch::channel(false);
        let server = tokio::spawn(serve_bound(app, listener, stop));
        let bare = RoleRequest {
            credential: "unknown".into(),
            operation: RoleOperation::Context,
        };
        let current = serde_json::to_vec(&RoleFrame {
            generation: crate::protocol::GENERATION,
            request: &bare,
        })?;
        assert!(serde_json::from_slice::<RoleRequest>(&current).is_err());
        for frame in [
            serde_json::to_vec(&bare)?,
            serde_json::to_vec(&RoleFrame {
                generation: 1,
                request: &bare,
            })?,
            serde_json::to_vec(&RoleFrame {
                generation: 2,
                request: &bare,
            })?,
            serde_json::to_vec(&RoleFrame {
                generation: 3,
                request: &bare,
            })?,
            serde_json::to_vec(&RoleFrame {
                generation: 4,
                request: &bare,
            })?,
            serde_json::to_vec(&RoleFrame {
                generation: 5,
                request: &bare,
            })?,
            serde_json::to_vec(&RoleFrame {
                generation: 7,
                request: &bare,
            })?,
        ] {
            let mut client = UnixStream::connect(&socket).await?;
            client
                .write_all(&[frame.as_slice(), b"\n"].concat())
                .await?;
            let closed = tokio::time::timeout(FIRST_FRAME_DEADLINE, client.read_u8()).await?;
            assert_eq!(
                closed.unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
        }
        stop_tx.send(true)?;
        server.await??;
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    fn unknown_context_frame() -> Vec<u8> {
        let mut frame = serde_json::to_vec(&RoleFrame {
            generation: crate::protocol::GENERATION,
            request: RoleRequest {
                credential: "unknown".into(),
                operation: RoleOperation::Context,
            },
        })
        .unwrap();
        frame.push(b'\n');
        frame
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
        next.write_all(&unknown_context_frame()).await.unwrap();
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
        next.write_all(&unknown_context_frame()).await.unwrap();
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
