use super::{
    history_scope, response_store, RoleFailure, RoleOperation, RolePeer, RoleRequest, RoleResponse,
};
use crate::diagnostics::baseline::Stage;
use crate::domain::{ExecutionContext, RolePeerProvenance};
use crate::operations::Application;
use anyhow::{bail, Context, Result};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;

pub(super) async fn permission_connection(
    owner: &crate::operations::PermissionOwner<'_>,
    request: RoleRequest,
    peer: RolePeer,
    nonce: String,
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    mut stop: watch::Receiver<Option<tokio::time::Instant>>,
) -> Result<()> {
    let mut trailing = [0; 1];
    let loss = async {
        tokio::select! {
            _ = stop.changed() => {}
            _ = owner.app.permission_closed() => {}
            _ = reader.read(&mut trailing) => {}
            _ = tokio::time::sleep_until(owner.call.transport.into()) => {}
        }
    };
    tokio::pin!(loss);
    let process = permission_frame(owner, request, peer, nonce);
    tokio::pin!(process);
    let result = tokio::select! {
        biased;
        _ = &mut loss => {
            owner.call.cancel();
            process.await
        }
        _ = owner.call.cancelled() => {
            owner.call.cancel();
            process.await
        }
        result = &mut process => result,
    };
    let fatal = result.as_ref().is_err_and(|error| {
        error.is::<RoleFailure>()
            || error.is::<tokio::task::JoinError>()
            || error.is::<tokio::sync::AcquireError>()
    });
    let mut flushed = None;
    if let Ok((frame, behavior)) = result {
        if owner.call.current() {
            let write = async {
                writer.write_all(&frame).await?;
                writer.flush().await
            };
            tokio::select! {
                biased;
                _ = &mut loss => owner.call.cancel(),
                result = write => {
                    if result.is_ok() {
                        flushed = behavior;
                    } else {
                        owner.call.cancel();
                    }
                }
            }
        }
    }
    owner.settle(flushed).await.map_err(|_| RoleFailure)?;
    anyhow::ensure!(!fatal, RoleFailure);
    Ok(())
}

async fn permission_frame(
    owner: &crate::operations::PermissionOwner<'_>,
    request: RoleRequest,
    peer: RolePeer,
    nonce: String,
) -> Result<(Vec<u8>, Option<&'static str>)> {
    let response = match dispatch_permission(owner, request, peer, nonce).await {
        Ok(result) => RoleResponse {
            ok: true,
            result,
            error: None,
        },
        Err(error)
            if error.is::<tokio::task::JoinError>() || error.is::<tokio::sync::AcquireError>() =>
        {
            return Err(RoleFailure.into());
        }
        Err(_) => {
            owner
                .work(None, |app| {
                    if app
                        .diagnostics
                        .record(
                            "warn",
                            "role.ipc.rejected",
                            "task_cli",
                            "rejected",
                            None,
                            serde_json::json!({"operation_kind":"permission_request"}),
                        )
                        .is_err()
                    {
                        let _ = crate::diagnostics::write_degraded_marker(
                            app.diagnostics.root(),
                            "role IPC rejection log failed",
                        );
                    }
                    Ok(())
                })
                .await?;
            RoleResponse {
                ok: false,
                result: serde_json::Value::Null,
                error: Some(
                    "Permission response unavailable. Check the request before continuing.".into(),
                ),
            }
        }
    };
    let behavior = response.result["hookSpecificOutput"]["decision"]["behavior"].as_str();
    let reserved = owner.call.reservation().filter(|_| response.ok);
    if reserved.is_some() || behavior == Some("allow") {
        anyhow::ensure!(behavior == reserved, RoleFailure);
    }
    let mut frame = serde_json::to_vec(&response)?;
    frame.push(b'\n');
    Ok((frame, reserved))
}

async fn dispatch_permission(
    owner: &crate::operations::PermissionOwner<'_>,
    mut request: RoleRequest,
    peer: RolePeer,
    nonce: String,
) -> Result<serde_json::Value> {
    let source = peer.clone();
    owner
        .work(Some(Stage::RoleSourcePermit), move |app| {
            app.supervisor.check_chat_role_source(&source)
        })
        .await?;
    let agy = request
        .credential
        .strip_prefix("agy-role-")
        .map(str::to_owned);
    if let Some(session) = agy.clone() {
        uuid::Uuid::parse_str(&session)?;
        let source = peer.clone();
        request.credential = owner
            .work(None, move |app| {
                app.supervisor
                    .agy_role_credential(&session, source, app.executable_path())
            })
            .await?;
    }
    let credential = request.credential.clone();
    let initial = owner
        .work(None, move |app| app.store.execution_context(&credential))
        .await?;
    let (session, generation, _, _) = role_invocation(&initial);
    permission_attachment(owner, session, generation).await?;
    let credential = request.credential.clone();
    let (context, provenance) = owner
        .work(Some(Stage::RolePeerPermit), move |app| {
            validate_attached_peer(app, &initial, &credential, peer, false)
        })
        .await?;
    let RoleRequest {
        credential,
        operation,
    } = request;
    let (actor, payload, hook) = owner
        .work(None, move |app| {
            {
                let attempt = history_scope(&context).2;
                let db = app.store.lock()?;
                if crate::workspace::setup::has_private_files(&db, attempt)? {
                    crate::workspace::setup::exclusions(&db, attempt)?
                        .check_value(&serde_json::to_value(&operation)?)?;
                }
            }
            let provider = match &context {
                ExecutionContext::Trip(c) => c.provider,
                ExecutionContext::SingleAgent(c) => c.provider,
            };
            if provider == crate::domain::Provider::Agy {
                if agy.as_deref() != Some(role_invocation(&context).0) {
                    bail!("AGY requires a managed role connection")
                }
                bail!("AGY accepts only native hook and scoped MCP operations")
            }
            let RoleOperation::PermissionRequest { envelope } = operation else {
                bail!("Permission connection required")
            };
            if envelope.payload["hook_event_name"] != "PermissionRequest" {
                bail!("permission bridge accepts only PermissionRequest hook events")
            }
            use crate::permissions::PermissionActor;
            let (receipt, actor) = match context {
                ExecutionContext::Trip(context) => (
                    app.store
                        .save_hook_event(&context, &envelope, &provenance)?,
                    PermissionActor::from(&context),
                ),
                ExecutionContext::SingleAgent(context) => (
                    app.store
                        .save_single_agent_hook_event(&context, &envelope, &provenance)?,
                    PermissionActor::single_agent(&app.store, &context)?,
                ),
            };
            let hook = receipt["hook_event_id"]
                .as_str()
                .context("Missing saved permission hook")?;
            Ok((actor, envelope.payload, hook.to_owned()))
        })
        .await?;
    owner
        .request(actor, credential, payload, nonce, Some(hook))
        .await
}

// Keep Supervisor's attachment predicates and cadence, but join the boot
// and Store lookups separately so no worker is borrowed over a poll sleep.
async fn permission_attachment(
    owner: &crate::operations::PermissionOwner<'_>,
    session: &str,
    generation: &str,
) -> Result<()> {
    let mut boot = None;
    let mut deadline = None;
    loop {
        let (session, generation) = (session.to_owned(), generation.to_owned());
        let waiting = deadline.is_some();
        let spawning = owner
            .work(None, move |app| {
                let attached = || {
                    app.supervisor
                        .attachment_generation_matches(&session, &generation)
                };
                match attached()? {
                    Some(true) => return Ok(None),
                    Some(false) => bail!("Session attached to a different role generation"),
                    None => {}
                }
                let boot = match boot {
                    Some(boot) => boot,
                    None => crate::supervisor::system_boot_identity()?,
                };
                if app
                    .store
                    .session_is_spawning_for_attachment(&session, &generation, &boot)?
                {
                    return Ok(Some(boot));
                }
                if waiting && attached()? != Some(true) {
                    bail!("Session stopped awaiting same-generation supervisor attachment")
                }
                Ok(None)
            })
            .await?;
        let Some(identity) = spawning else {
            return Ok(());
        };
        boot = Some(identity);
        let Some(until) = deadline else {
            deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
            continue;
        };
        if std::time::Instant::now() >= until {
            bail!("Session timed out awaiting same-generation supervisor attachment")
        }
        tokio::select! {
            biased;
            _ = owner.call.cancelled() => bail!("Permission connection ended"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
        }
    }
}

pub(super) fn role_invocation(context: &ExecutionContext) -> (&str, &str, &str, &str) {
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

fn validate_attached_peer(
    app: &Application,
    initial: &ExecutionContext,
    credential: &str,
    peer: RolePeer,
    manager_notice: bool,
) -> Result<(ExecutionContext, RolePeerProvenance)> {
    let context = match initial {
        ExecutionContext::Trip(_) => ExecutionContext::Trip(app.store.role_context(credential)?),
        ExecutionContext::SingleAgent(_) => {
            let context = app.store.execution_context(credential)?;
            if !matches!(&context, ExecutionContext::SingleAgent(_)) {
                bail!("role credential changed execution branch during supervisor attachment")
            }
            context
        }
    };
    let invocation = role_invocation(&context);
    if invocation != role_invocation(initial) {
        bail!("role credential changed session, generation, or invocation during supervisor attachment")
    }
    let provenance = app
        .supervisor
        .validate_role_peer(invocation.0, invocation.1, peer)?;
    match &context {
        ExecutionContext::Trip(role) if role.provider == crate::domain::Provider::Codex => {
            let connection = app.store.lock()?;
            crate::store::require_codex_trip_peer(
                &connection,
                invocation.0,
                &role.role.to_string(),
                &provenance,
                None,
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
    Ok((context, provenance))
}

pub(super) async fn validate_request_peer(
    app: &Application,
    credential: &str,
    peer: RolePeer,
    catalog: Option<Vec<String>>,
    attended_tool: Option<String>,
    manager_notice: bool,
) -> Result<(ExecutionContext, RolePeerProvenance)> {
    let lookup = credential.to_owned();
    let initial = response_store(app, move |store| store.execution_context(&lookup)).await?;
    let (session_id, generation_id, _, _) = role_invocation(&initial);
    app.supervisor
        .await_role_attachment(session_id, generation_id)
        .await?;

    let permit = Stage::RolePeerPermit
        .start()
        .result(Arc::clone(&app.blocking_operations).acquire_owned().await)
        .context("blocking operation admission is unavailable")?;
    let app = app.clone();
    let credential = credential.to_owned();
    tokio::task::spawn_blocking(move || {
        // A disconnected client can drop the waiter while peer inventory runs.
        let _permit = permit;
        let (context, provenance) =
            validate_attached_peer(&app, &initial, &credential, peer, manager_notice)?;
        let invocation = role_invocation(&context);
        if let Some(catalog) = catalog {
            app.supervisor.record_role_tool_inventory(
                (invocation.0, invocation.1, invocation.3),
                &provenance,
                app.executable_path(),
                &catalog,
            )?;
        }
        if let Some(tool) = attended_tool {
            app.supervisor.require_returned_role_helper(
                (invocation.0, invocation.1, invocation.3),
                &provenance,
                &tool,
            )?;
        }
        Ok((context, provenance))
    })
    .await
    .context("join role peer validation")?
}
