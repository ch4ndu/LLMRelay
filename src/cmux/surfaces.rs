use super::{
    attachment_command, bounded_detail, cmux_diagnostic, cmux_rpc, extract_surface_ids,
    inspect_global_tree, parse_global_tree, require_persistent_cmux_contract, shell_quote,
    verify_empty_resume_metadata, verify_health_surface, CmuxCommandError, TreePresence,
    RECORDED_OUTPUT_LIMIT,
};
use crate::domain::{
    AttachmentBinding, CmuxAttachmentMode, CmuxKeyboardControlAction, CmuxKeyboardControlOutcome,
    CmuxSessionSurface, CmuxTaskWorkspace, CmuxViewOutcome, TranscriptFrame, TranscriptPage,
};
use crate::operations::Application;
use crate::transcript;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;

#[cfg(test)]
use super::TEST_INTERRUPT_WORKSPACE_CREATE_BEFORE_BIND;

/// The persistent dashboard protocol is intentionally separate from the
/// migration-024 route API above.  A View operation reserves durable
/// presentation state before any cmux RPC and always starts a newly-created
/// physical terminal as view-only.  It never obtains a human input lease.
pub fn view(
    app: &Application,
    service_boot_id: &str,
    operation_id: &str,
    session_id: &str,
) -> Result<CmuxViewOutcome> {
    view_at_epoch(app, service_boot_id, operation_id, session_id, None)
}

pub(crate) fn view_at_epoch(
    app: &Application,
    service_boot_id: &str,
    operation_id: &str,
    session_id: &str,
    expected_epoch: Option<&str>,
) -> Result<CmuxViewOutcome> {
    uuid::Uuid::parse_str(operation_id).context("cmux view operation must be a UUID")?;
    uuid::Uuid::parse_str(session_id).context("cmux view session must be a UUID")?;
    if app.service_boot_id() != service_boot_id {
        return Err(anyhow!(
            "cmux view service boot is not the current authenticated service"
        ));
    }
    if let Some(outcome) = app.store.reserve_cmux_view_at_epoch(
        operation_id,
        service_boot_id,
        session_id,
        expected_epoch,
    )? {
        return Ok(outcome);
    }

    let outcome = match view_fresh(app, service_boot_id, session_id, operation_id, expected_epoch) {
        Ok(outcome) => outcome,
        Err(error) => CmuxViewOutcome {
            state: "failed".to_owned(),
            message: format!(
                "The cmux presentation request stopped before it could safely create or focus a terminal: {}. No provider, workflow, approval, or native-resume action was requested.",
                bounded_detail(&error.to_string())
            ),
            retry_available: true,
            surface: None,
            recorded_output: None,
        },
    };
    app.store
        .finish_cmux_view_operation(operation_id, &outcome)?;
    cmux_diagnostic(
        app,
        if outcome.state == "failed" {
            "warn"
        } else {
            "info"
        },
        "cmux.view",
        &outcome.state,
        Some(operation_id),
        json!({
            "session_id": session_id,
            "surface_route_id": outcome.surface.as_ref().map(|surface| surface.id.as_str()),
            "binding_revision": outcome.surface.as_ref().map(|surface| surface.binding_revision),
        }),
    );
    Ok(outcome)
}

/// Changes only the desired keyboard state.  The existing authenticated
/// attachment connection later applies the exact revision; browser JSON never
/// carries a lease secret or a takeover capability.
pub fn set_keyboard_control(
    app: &Application,
    service_boot_id: &str,
    operation_id: &str,
    session_id: &str,
    surface_route_id: &str,
    expected_binding_revision: i64,
    expected_control_revision: i64,
    action: CmuxKeyboardControlAction,
) -> Result<CmuxKeyboardControlOutcome> {
    if app.service_boot_id() != service_boot_id {
        return Err(anyhow!(
            "cmux keyboard-control service boot is not the current authenticated service"
        ));
    }
    if let Some(outcome) = app.store.cmux_keyboard_control_receipt(
        operation_id,
        service_boot_id,
        session_id,
        surface_route_id,
        expected_binding_revision,
        expected_control_revision,
        action,
    )? {
        return Ok(outcome);
    }
    let surface = app.store.cmux_session_surface(surface_route_id)?;
    if surface.service_boot_id != service_boot_id
        || surface.binding.session_id != session_id
        || surface.binding_revision != expected_binding_revision
    {
        return Err(anyhow!(
            "cmux keyboard-control route does not belong to this exact current session binding"
        ));
    }
    // This browser operation records only a desired revision; it neither
    // obtains nor returns a lease. It still requires Supervisor's current
    // OS-backed attachment binding before it can advance that desired state.
    // Actual input acquisition remains confined to the authenticated
    // attachment connection, where the same fence guards the secret.
    let current_binding = app
        .supervisor
        .establish_attachment(session_id)
        .context("cmux keyboard-control route is stale for the current provider binding")?;
    if current_binding != surface.binding {
        return Err(anyhow!(
            "cmux keyboard-control route no longer matches the exact live provider binding"
        ));
    }
    let outcome = app.store.set_cmux_keyboard_control(
        operation_id,
        service_boot_id,
        session_id,
        surface_route_id,
        expected_binding_revision,
        expected_control_revision,
        action,
    )?;
    cmux_diagnostic(
        app,
        "info",
        "cmux.control.desired",
        "pending",
        Some(operation_id),
        json!({
            "session_id": session_id,
            "surface_route_id": surface_route_id,
            "binding_revision": expected_binding_revision,
            "control_revision": outcome.surface.control_revision,
            "desired_input_state": outcome.surface.desired_input_state,
        }),
    );
    Ok(outcome)
}

/// An explicit authenticated discard can retire only an uncertain new-protocol
/// row.  Looking up migration-024 IDs through this path fails before any
/// cmux surface is addressed, which keeps those historical rows audit-only.
pub fn discard_unknown_surface(
    app: &Application,
    service_boot_id: &str,
    operation_id: &str,
    surface_route_id: &str,
    session_id: &str,
) -> Result<CmuxViewOutcome> {
    if app.service_boot_id() != service_boot_id {
        return Err(anyhow!(
            "cmux unknown-discard service boot is not the current authenticated service"
        ));
    }
    uuid::Uuid::parse_str(operation_id).context("cmux discard operation must be a UUID")?;
    uuid::Uuid::parse_str(session_id).context("cmux discard session must be a UUID")?;
    let existing = app.store.cmux_session_surface(surface_route_id)?;
    if existing.service_boot_id != service_boot_id || existing.binding.session_id != session_id {
        return Err(anyhow!(
            "cmux unknown-discard route does not belong to this service and session"
        ));
    }
    let surface = app.store.discard_unknown_cmux_session_surface(
        operation_id,
        service_boot_id,
        surface_route_id,
        &existing.binding,
    )?;
    let outcome = CmuxViewOutcome {
        state: "failed".to_owned(),
        message: "The unknown cmux reservation was discarded without addressing, closing, focusing, or retrying any possible terminal. A later explicit View may reserve a fresh view-only surface.".to_owned(),
        retry_available: true,
        surface: Some(surface.clone()),
        recorded_output: None,
    };
    cmux_diagnostic(
        app,
        "info",
        "cmux.surface.unknown_discarded",
        "retired",
        Some(operation_id),
        json!({
            "session_id": session_id,
            "surface_route_id": surface.id,
            "binding_revision": surface.binding_revision,
        }),
    );
    Ok(outcome)
}

pub(super) fn view_fresh(
    app: &Application,
    service_boot_id: &str,
    session_id: &str,
    operation_id: &str,
    expected_epoch: Option<&str>,
) -> Result<CmuxViewOutcome> {
    let session = app.store.session_json(session_id)?;
    let attachment = if session["status"].as_str() == Some("running") {
        app.supervisor.establish_attachment(session_id).ok()
    } else {
        None
    };
    let epoch = match &attachment {
        Some(binding) => binding.transcript_epoch.as_str(),
        None => session["transcript_epoch"]
            .as_str()
            .ok_or_else(|| anyhow!("session has no transcript epoch"))?,
    };
    if expected_epoch.is_some_and(|expected| epoch != expected) {
        bail!("Session output changed. Refresh and select the session again.")
    }
    let Some(binding) = attachment.as_ref() else {
        return persistent_recorded_output(app, session_id, epoch);
    };
    if !app.automatic_cmux_routing_permitted() {
        let manual = attachment_command(app, binding, None, CmuxAttachmentMode::Watch)?;
        return Ok(CmuxViewOutcome {
            state: "failed".to_owned(),
            message: format!("Automatic cmux presentation has no current process proof. Pair this background instance from a cmux terminal with agentpane service pair-cmux --data-dir <instance>, or start the foreground service there. Manual attachment: {manual}"),
            retry_available: false,
            surface: None,
            recorded_output: None,
        });
    }
    let task_id = session["task_id"]
        .as_str()
        .ok_or_else(|| anyhow!("running session has no task identity"))?;
    let (workspace, workspace_created) = app
        .store
        .reserve_cmux_task_workspace(service_boot_id, task_id)?;
    let (surface, surface_created) =
        app.store
            .reserve_cmux_session_surface(service_boot_id, &workspace.id, binding)?;

    if workspace.state == "unknown" || surface.surface_state == "unknown" {
        return Ok(uncertain_surface_outcome(surface));
    }

    if let Err(error) = require_persistent_cmux_contract(app) {
        if workspace_created {
            let _ = app.store.fail_cmux_task_workspace_reservation(
                &workspace.id,
                service_boot_id,
                &format!("cmux contract is unavailable: {error}"),
            );
        } else if surface_created {
            let _ = app.store.fail_cmux_session_surface_reservation(
                &surface.id,
                service_boot_id,
                &format!("cmux contract is unavailable: {error}"),
            );
        }
        return Ok(CmuxViewOutcome {
            state: "failed".to_owned(),
            message: format!(
                "cmux endpoint access or its persistent-routing contract is unavailable: {}. Pairing cannot override cmux endpoint policy. Manual attachment: {}",
                bounded_detail(&error), attachment_command(app, binding, None, CmuxAttachmentMode::Watch)?
            ),
            retry_available: true,
            surface: Some(surface),
            recorded_output: None,
        });
    }

    if surface_created {
        return create_reserved_surface(app, service_boot_id, workspace, surface, operation_id);
    }
    view_existing_surface(app, service_boot_id, workspace, surface, operation_id)
}

pub(super) fn create_reserved_surface(
    app: &Application,
    service_boot_id: &str,
    workspace: CmuxTaskWorkspace,
    surface: CmuxSessionSurface,
    operation_id: &str,
) -> Result<CmuxViewOutcome> {
    match workspace.state.as_str() {
        "opening" => {
            if !app.store.claim_cmux_task_workspace_create(
                &workspace.id,
                &surface.id,
                service_boot_id,
            )? {
                if workspace.opening_surface_id.as_deref() == Some(surface.id.as_str()) {
                    // A prior request already became the durable creator. It
                    // may have crossed the external boundary, so a later view
                    // must not issue a second workspace.create.
                    let surface = app.store.mark_cmux_workspace_create_unknown(
                        &workspace.id,
                        &surface.id,
                        service_boot_id,
                        "a previous durable workspace-create reservation may have reached cmux; no automatic retry is safe",
                    )?;
                    return Ok(uncertain_surface_outcome(surface));
                }
                return Ok(pending_surface_outcome(
                    surface,
                    "Another exact session surface is creating this task workspace. This action did not select, focus, or create any fallback terminal.",
                ));
            }
            let command = persistent_attachment_command(app, &surface.binding, &surface)?;
            let cwd = app
                .paths
                .root
                .to_str()
                .ok_or_else(|| anyhow!("AgentPane data directory is not valid UTF-8"))?;
            let result = cmux_rpc(
                app,
                "workspace.create",
                json!({
                    "cwd": cwd,
                    "initial_command": command,
                    "focus": false,
                }),
            );
            let (workspace_id, surface_id) = match result.and_then(|value| extract_surface_ids(&value)) {
                Ok(ids) => ids,
                Err(error) => {
                    return workspace_create_error_outcome(
                        app,
                        service_boot_id,
                        &workspace,
                        &surface,
                        error,
                    )
                }
            };
            if let Err(error) = verify_new_surface_contract(app, &workspace_id, &surface_id) {
                let surface = app.store.mark_cmux_workspace_create_unknown(
                    &workspace.id,
                    &surface.id,
                    service_boot_id,
                    &format!("workspace create returned IDs but exact health or empty-resume validation was uncertain: {}", error.message()),
                )?;
                return Ok(uncertain_surface_outcome(surface));
            }
            #[cfg(test)]
            if TEST_INTERRUPT_WORKSPACE_CREATE_BEFORE_BIND.with(|armed| armed.replace(false)) {
                anyhow::bail!("injected interruption before cmux binding persistence")
            }
            let surface = app.store.mark_cmux_workspace_and_initial_surface_open(
                &workspace.id,
                &surface.id,
                service_boot_id,
                &workspace_id,
                &surface_id,
            )?;
            focus_persistent_surface(app, service_boot_id, surface, operation_id, true)
        }
        "open" => create_targeted_surface(app, service_boot_id, workspace, surface, operation_id),
        "unknown" => Ok(uncertain_surface_outcome(surface)),
        _ => Ok(CmuxViewOutcome {
            state: "failed".to_owned(),
            message: "The durable cmux task-workspace reservation is no longer eligible for an automatic create. No terminal was addressed; choose View output again to make a fresh explicit request.".to_owned(),
            retry_available: true,
            surface: Some(surface),
            recorded_output: None,
        }),
    }
}

pub(super) fn create_targeted_surface(
    app: &Application,
    service_boot_id: &str,
    workspace: CmuxTaskWorkspace,
    surface: CmuxSessionSurface,
    operation_id: &str,
) -> Result<CmuxViewOutcome> {
    let Some(workspace_id) = workspace.workspace_id.as_deref() else {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            "the durable open task workspace has no exact cmux workspace identity",
        )?;
        return Ok(uncertain_surface_outcome(surface));
    };
    if !app
        .store
        .claim_cmux_targeted_surface_create(&workspace.id, &surface.id, service_boot_id)?
    {
        return Ok(pending_surface_outcome(
            surface,
            "Another exact action is already crossing the durable targeted-surface create boundary. This action did not issue a second create, select another terminal, or change keyboard control.",
        ));
    }
    // Closing the last terminal can remove its workspace. Validate the parent
    // before creating another role surface in the durable workspace identity.
    match cmux_rpc(app, "system.tree", json!({"all_windows": true}))
        .and_then(|value| parse_global_tree(&value))
    {
        Ok(inventory) if !inventory.contains_key(workspace_id) => {
            app.store.mark_cmux_task_workspace_lost(
                &workspace.id,
                service_boot_id,
                workspace_id,
            )?;
            return Ok(loss_retirement_outcome(
                app.store.cmux_session_surface(&surface.id)?,
                "The task workspace no longer exists in cmux. View again to create a fresh view-only workspace.",
            ));
        }
        Ok(_) => {}
        Err(error) => {
            let surface = app.store.mark_cmux_targeted_surface_unknown(
                &surface.id,
                service_boot_id,
                &format!(
                    "task workspace could not be verified before targeted create: {}",
                    error.message()
                ),
            )?;
            return Ok(uncertain_surface_outcome(surface));
        }
    }
    let command = persistent_attachment_command(app, &surface.binding, &surface)?;
    let cwd = app
        .paths
        .root
        .to_str()
        .ok_or_else(|| anyhow!("AgentPane data directory is not valid UTF-8"))?;
    let result = cmux_rpc(
        app,
        "surface.create",
        json!({
            "workspace_id": workspace_id,
            "type": "terminal",
            "cwd": cwd,
            "initial_command": command,
            "focus": false,
        }),
    );
    let (returned_workspace_id, surface_id) = match result
        .and_then(|value| extract_surface_ids(&value))
    {
        Ok(ids) => ids,
        Err(error) => return targeted_create_error_outcome(app, service_boot_id, &surface, error),
    };
    if returned_workspace_id != workspace_id {
        return targeted_create_error_outcome(
            app,
            service_boot_id,
            &surface,
            CmuxCommandError::Failed(
                "cmux targeted surface.create returned a different workspace identity".to_owned(),
            ),
        );
    }
    if let Err(error) = verify_new_surface_contract(app, workspace_id, &surface_id) {
        let surface = app.store.mark_cmux_targeted_surface_unknown(
            &surface.id,
            service_boot_id,
            &format!(
                "targeted surface create returned IDs but exact health or empty-resume validation was uncertain: {}",
                error.message()
            ),
        )?;
        return Ok(uncertain_surface_outcome(surface));
    }
    let surface = app.store.mark_cmux_targeted_surface_open(
        &surface.id,
        service_boot_id,
        workspace_id,
        &surface_id,
    )?;
    focus_persistent_surface(app, service_boot_id, surface, operation_id, true)
}

fn workspace_create_error_outcome(
    app: &Application,
    service_boot_id: &str,
    workspace: &CmuxTaskWorkspace,
    surface: &CmuxSessionSurface,
    error: CmuxCommandError,
) -> Result<CmuxViewOutcome> {
    match error {
        CmuxCommandError::Unavailable(_) | CmuxCommandError::AccessDenied(_) => {
            app.store.fail_cmux_task_workspace_reservation(
                &workspace.id,
                service_boot_id,
                &format!(
                    "workspace.create was not dispatched successfully: {}",
                    error.message()
                ),
            )?;
            let surface = app.store.cmux_session_surface(&surface.id)?;
            Ok(CmuxViewOutcome {
                state: "failed".to_owned(),
                message: format!(
                    "cmux could not create the task workspace: {}. No current workspace, title, shell, or first-surface fallback was used.",
                    bounded_detail(&error.message())
                ),
                retry_available: true,
                surface: Some(surface),
                recorded_output: None,
            })
        }
        _ => {
            let surface = app.store.mark_cmux_workspace_create_unknown(
                &workspace.id,
                &surface.id,
                service_boot_id,
                &format!(
                    "workspace.create has an uncertain result: {}",
                    error.message()
                ),
            )?;
            Ok(uncertain_surface_outcome(surface))
        }
    }
}

fn targeted_create_error_outcome(
    app: &Application,
    service_boot_id: &str,
    surface: &CmuxSessionSurface,
    error: CmuxCommandError,
) -> Result<CmuxViewOutcome> {
    match error {
        CmuxCommandError::Unavailable(_) | CmuxCommandError::AccessDenied(_) => {
            let surface = app.store.fail_cmux_session_surface_reservation(
                &surface.id,
                service_boot_id,
                &format!(
                    "targeted surface.create was not dispatched successfully: {}",
                    error.message()
                ),
            )?;
            Ok(CmuxViewOutcome {
                state: "failed".to_owned(),
                message: format!(
                    "cmux could not create the targeted task terminal: {}. No unrelated surface was selected or addressed.",
                    bounded_detail(&error.message())
                ),
                retry_available: true,
                surface: Some(surface),
                recorded_output: None,
            })
        }
        _ => {
            let surface = app.store.mark_cmux_targeted_surface_unknown(
                &surface.id,
                service_boot_id,
                &format!(
                    "targeted surface.create has an uncertain result: {}",
                    error.message()
                ),
            )?;
            Ok(uncertain_surface_outcome(surface))
        }
    }
}

fn verify_new_surface_contract(
    app: &Application,
    workspace_id: &str,
    surface_id: &str,
) -> std::result::Result<(), CmuxCommandError> {
    let health = cmux_rpc(
        app,
        "surface.health",
        json!({"workspace_id": workspace_id, "surface_id": surface_id}),
    )?;
    verify_health_surface(&health, workspace_id, surface_id)?;
    let resume = cmux_rpc(
        app,
        "surface.resume.get",
        json!({"workspace_id": workspace_id, "surface_id": surface_id}),
    )?;
    verify_empty_resume_metadata(&resume, workspace_id, surface_id)
}

pub(super) fn view_existing_surface(
    app: &Application,
    service_boot_id: &str,
    workspace: CmuxTaskWorkspace,
    surface: CmuxSessionSurface,
    operation_id: &str,
) -> Result<CmuxViewOutcome> {
    if surface.surface_state == "unknown" {
        return Ok(uncertain_surface_outcome(surface));
    }
    if surface.surface_state == "opening" {
        if workspace.state == "open" && workspace.workspace_id.is_some() {
            return create_targeted_surface(app, service_boot_id, workspace, surface, operation_id);
        }
        return Ok(pending_surface_outcome(
            surface,
            "The exact cmux terminal reservation is still settling. This action did not issue a second create, select another surface, or request keyboard control.",
        ));
    }
    if surface.surface_state != "open" {
        return Ok(CmuxViewOutcome {
            state: "failed".to_owned(),
            message: "The prior cmux terminal is historical and will not be focused, respawned, injected into, or closed. Choose View output again to request a new view-only surface.".to_owned(),
            retry_available: true,
            surface: Some(surface),
            recorded_output: None,
        });
    }
    if !matches!(surface.attachment_state.as_str(), "pending" | "live") {
        return Ok(CmuxViewOutcome {
            state: "failed".to_owned(),
            message: "The prior cmux attachment ended or failed. Its terminal remains historical; the next explicit View creates a fresh view-only surface in the same task workspace.".to_owned(),
            retry_available: true,
            surface: Some(surface),
            recorded_output: None,
        });
    }
    let (Some(workspace_id), Some(surface_id)) = (
        workspace.workspace_id.as_deref(),
        surface.surface_id.as_deref(),
    ) else {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            "the durable open route has no exact workspace and terminal identity",
        )?;
        return Ok(uncertain_surface_outcome(surface));
    };
    if surface.workspace_id.as_deref() != Some(workspace_id) {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            "the session surface does not match its durable task-workspace identity",
        )?;
        return Ok(uncertain_surface_outcome(surface));
    }

    match inspect_global_tree(app, workspace_id, surface_id) {
        Ok(TreePresence::Present) => {}
        Ok(TreePresence::WorkspaceMissing) => {
            app.store.mark_cmux_task_workspace_lost(
                &workspace.id,
                service_boot_id,
                workspace_id,
            )?;
            cmux_diagnostic(
                app,
                "warn",
                "cmux.workspace.loss_classified",
                "lost",
                Some(operation_id),
                json!({
                    "task_workspace_id": workspace.id,
                    "workspace_id": workspace_id,
                    "surface_route_id": surface.id,
                    "source": "validated_system_tree",
                }),
            );
            return Ok(loss_retirement_outcome(
                app.store.cmux_session_surface(&surface.id)?,
                "The validated workspace loss is recorded, but its exact live attachment remains in the retirement interval. This View did not reserve, create, or focus a replacement. The authenticated connection must receive Retire, clear its in-memory lease, and record ended; an observed bounded exact lease expiry is the only alternate retirement proof.",
            ));
        }
        Ok(TreePresence::SurfaceMissing) => {
            app.store.mark_cmux_session_surface_lost(
                &surface.id,
                service_boot_id,
                workspace_id,
                surface_id,
            )?;
            cmux_diagnostic(
                app,
                "warn",
                "cmux.surface.loss_classified",
                "lost",
                Some(operation_id),
                json!({
                    "task_workspace_id": workspace.id,
                    "workspace_id": workspace_id,
                    "surface_route_id": surface.id,
                    "surface_id": surface_id,
                    "source": "validated_system_tree",
                }),
            );
            return Ok(loss_retirement_outcome(
                app.store.cmux_session_surface(&surface.id)?,
                "The validated terminal loss is recorded, but its exact live attachment remains in the retirement interval. This View did not reserve, create, or focus a replacement. The authenticated connection must receive Retire, clear its in-memory lease, and record ended; an observed bounded exact lease expiry is the only alternate retirement proof.",
            ));
        }
        Err(error) => {
            let surface = app.store.mark_cmux_session_surface_observation_unknown(
                &surface.id,
                service_boot_id,
                &format!(
                    "a global cmux tree did not meet the bounded exact loss schema: {}",
                    error.message()
                ),
            )?;
            return Ok(uncertain_surface_outcome(surface));
        }
    }

    let health = cmux_rpc(
        app,
        "surface.health",
        json!({"workspace_id": workspace_id, "surface_id": surface_id}),
    )
    .and_then(|value| verify_health_surface(&value, workspace_id, surface_id));
    if let Err(error) = health {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            &format!(
                "the exact owned surface could not be health-validated: {}",
                error.message()
            ),
        )?;
        return Ok(uncertain_surface_outcome(surface));
    }
    focus_persistent_surface(app, service_boot_id, surface, operation_id, false)
}

fn loss_retirement_outcome(surface: CmuxSessionSurface, message: &str) -> CmuxViewOutcome {
    let retirement_pending = surface.attachment_state == "live";
    CmuxViewOutcome {
        state: if retirement_pending {
            "pending".to_owned()
        } else {
            "failed".to_owned()
        },
        message: if retirement_pending {
            message.to_owned()
        } else {
            "The validated cmux loss is historical and no live attachment remains. This operation intentionally did not create a replacement; submit a new explicit View after the durable retirement record is complete."
                .to_owned()
        },
        retry_available: !retirement_pending,
        surface: Some(surface),
        recorded_output: None,
    }
}

fn focus_persistent_surface(
    app: &Application,
    service_boot_id: &str,
    surface: CmuxSessionSurface,
    operation_id: &str,
    created: bool,
) -> Result<CmuxViewOutcome> {
    let (Some(workspace_id), Some(surface_id)) = (
        surface.workspace_id.as_deref(),
        surface.surface_id.as_deref(),
    ) else {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            "a route saved as open has no exact physical terminal identity",
        )?;
        return Ok(uncertain_surface_outcome(surface));
    };
    if let Err(error) = cmux_rpc(
        app,
        "surface.focus",
        json!({"workspace_id": workspace_id, "surface_id": surface_id}),
    ) {
        let surface = app.store.mark_cmux_session_surface_observation_unknown(
            &surface.id,
            service_boot_id,
            &format!(
                "cmux could not focus the exact owned terminal: {}",
                error.message()
            ),
        )?;
        return Ok(uncertain_surface_outcome(surface));
    }
    cmux_diagnostic(
        app,
        "info",
        if created {
            "cmux.surface.created_and_focused"
        } else {
            "cmux.surface.focused"
        },
        "ok",
        Some(operation_id),
        json!({
            "surface_route_id": surface.id,
            "binding_revision": surface.binding_revision,
            "workspace_id": workspace_id,
            "surface_id": surface_id,
        }),
    );
    Ok(live_surface_outcome(surface, created))
}

fn pending_surface_outcome(surface: CmuxSessionSurface, message: &str) -> CmuxViewOutcome {
    CmuxViewOutcome {
        state: "pending".to_owned(),
        message: message.to_owned(),
        retry_available: false,
        surface: Some(surface),
        recorded_output: None,
    }
}

fn uncertain_surface_outcome(surface: CmuxSessionSurface) -> CmuxViewOutcome {
    let live = surface.attachment_state == "live";
    CmuxViewOutcome {
        state: if live { "unknown_live" } else { "unknown" }.to_owned(),
        message: if live {
            "The exact attachment remains connected, but cmux presentation state is uncertain. This View did not change its existing input lease or control revision; it cannot be focused, discarded, recreated, or used for a new keyboard-control action until that live attachment ends. No loss was inferred and no create was retried.".to_owned()
        } else {
            "The cmux create or observation result is uncertain. No loss was inferred, no terminal was selected by fallback, and no automatic retry will occur. Detach any exact live child first, then explicitly discard this reservation before requesting another View.".to_owned()
        },
        retry_available: false,
        surface: Some(surface),
        recorded_output: None,
    }
}

fn live_surface_outcome(surface: CmuxSessionSurface, created: bool) -> CmuxViewOutcome {
    let state = if surface.attachment_state == "pending" {
        "pending"
    } else if surface.actual_input_state == "control" {
        "control"
    } else if surface.actual_input_state == "blocked" {
        "blocked"
    } else {
        "view_only"
    };
    let message = if surface.attachment_state == "pending" {
        if created {
            "Created and focused one exact task terminal. Its mode-neutral attachment is connecting view-only; Take keyboard control remains pending until that authenticated connection is live."
        } else {
            "Focused the exact task terminal. Its mode-neutral attachment is still connecting view-only; this action did not request or change keyboard control."
        }
    } else if surface.actual_input_state == "control" {
        "Focused the exact task terminal while its existing authenticated attachment retains keyboard control. View output did not acquire, release, renew, resize, or take over that lease."
    } else if surface.actual_input_state == "blocked" {
        "Focused the exact task terminal. Another terminal still has keyboard control. View output left it unchanged."
    } else if created {
        "Created and focused one exact task terminal in view-only mode. It replays retained output for this exact epoch and does not restart the provider, resume a workflow, or restore prior keyboard control."
    } else {
        "Focused the exact task terminal without changing its existing keyboard-control state. Provider lifecycle, workflow gates, approvals, and native resume remain outside cmux."
    };
    CmuxViewOutcome {
        state: state.to_owned(),
        message: message.to_owned(),
        retry_available: true,
        surface: Some(surface),
        recorded_output: None,
    }
}

fn persistent_recorded_output(
    app: &Application,
    session_id: &str,
    transcript_epoch: &str,
) -> Result<CmuxViewOutcome> {
    uuid::Uuid::parse_str(transcript_epoch).context("recorded output epoch must be a UUID")?;
    let recorded_output = match transcript::read_attachment_frames(
        &app.paths.transcripts,
        session_id,
        transcript_epoch,
        None,
        0,
        RECORDED_OUTPUT_LIMIT,
    ) {
        Ok(page) => page,
        Err(error) => TranscriptPage {
            frames: vec![TranscriptFrame {
                epoch: transcript_epoch.to_owned(),
                sequence: 0,
                captured_at: chrono::Utc::now().to_rfc3339(),
                encoding: "utf8".to_owned(),
                data: format!(
                    "No retained recorded output is available for this exact session epoch: {}",
                    bounded_detail(&error.to_string())
                ),
                gap: true,
            }],
            next_epoch: Some(transcript_epoch.to_owned()),
            next_sequence: 0,
            has_more: false,
        },
    };
    Ok(CmuxViewOutcome {
        state: "recorded_output".to_owned(),
        message: "This session is no longer attachable. Showing only bounded retained output for its exact prior epoch; no provider restart, workflow resume, native resume, or input lease was requested.".to_owned(),
        retry_available: false,
        surface: None,
        recorded_output: Some(recorded_output),
    })
}

fn persistent_attachment_command(
    app: &Application,
    binding: &AttachmentBinding,
    surface: &CmuxSessionSurface,
) -> Result<String> {
    binding
        .validate_route_identifiers()
        .map_err(|error| anyhow!(error))?;
    uuid::Uuid::parse_str(&surface.id).context("cmux session surface must be a UUID")?;
    if surface.binding != *binding || surface.binding_revision <= 0 {
        return Err(anyhow!(
            "persistent attachment command does not match the exact reserved surface binding"
        ));
    }
    let executable = app
        .executable_path()
        .to_str()
        .ok_or_else(|| anyhow!("AgentPane executable path is not valid UTF-8"))?;
    let data_dir = app
        .paths
        .root
        .to_str()
        .ok_or_else(|| anyhow!("AgentPane data directory is not valid UTF-8"))?;
    let argv = vec![
        executable.to_owned(),
        "attach".to_owned(),
        "--data-dir".to_owned(),
        data_dir.to_owned(),
        "--session".to_owned(),
        binding.session_id.clone(),
        "--expected-generation".to_owned(),
        binding.role_generation_id.clone(),
        "--expected-epoch".to_owned(),
        binding.transcript_epoch.clone(),
        "--expected-pid".to_owned(),
        binding.process.pid.to_string(),
        "--expected-process-group".to_owned(),
        binding.process.process_group_id.to_string(),
        "--expected-start-marker".to_owned(),
        binding.process.native_start_marker.clone(),
        "--expected-observed-at".to_owned(),
        binding.process.observed_started_at.clone(),
        "--cmux-surface-route-id".to_owned(),
        surface.id.clone(),
        "--cmux-binding-revision".to_owned(),
        surface.binding_revision.to_string(),
        "--view-only".to_owned(),
    ];
    Ok(argv
        .iter()
        .map(|value| shell_quote(value))
        .collect::<Vec<_>>()
        .join(" "))
}
