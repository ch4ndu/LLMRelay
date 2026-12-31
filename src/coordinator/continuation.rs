use super::{
    control_failure_payload, finish_control_in_transaction, open_coordinator_failure,
    require_continue_ownership, restore_paused_attention_after_refusal,
    unresolved_workspace_for_claim, ControlObservation,
};
use crate::operations::Application;
use crate::workflow::task_access;
use anyhow::{bail, Result};
use chrono::Utc;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

enum ContinueRefusal {
    Ownership(serde_json::Value),
    Stale(&'static str),
}

pub(super) fn disposition_continue_ownership_in(
    tx: &Transaction<'_>,
    id: &str,
    task: &str,
    attempt: &str,
    reason: &str,
    coordinator_failure: Option<&str>,
) -> Result<serde_json::Value> {
    let workspace_id = unresolved_workspace_for_claim(tx, attempt)?;
    let recovery_required = workspace_id.is_some();
    let now = Utc::now().to_rfc3339();
    let changed = tx.execute(
        "UPDATE controls SET state=?1,
                payload_json=CASE WHEN ?8 IS NULL
                  THEN json_set(payload_json,'$.failure',?2,'$.next_action',?3)
                  ELSE json_set(payload_json,'$.failure',?2,'$.next_action',?3,'$.recovery_id',?8)
                END,updated_at=?4
         WHERE id=?5 AND attempt_id=?6 AND kind='continue' AND state IN ('requested','draining')
           AND EXISTS(SELECT 1 FROM attempts WHERE id=?6 AND task_id=?7)",
        params![
            if recovery_required { "recovery_required" } else { "rejected" },
            reason,
            if recovery_required {
                "Use the exact workspace reservation recovery action; generic control recovery cannot dispose repository ownership."
            } else if coordinator_failure.is_some() {
                "Open the failed step's recovery item and choose Retry step or Cancel task; Continue cannot release it."
            } else {
                "Submit a corrected, newly authorized control."
            },
            now, id, attempt, task, coordinator_failure,
        ],
    )?;
    if changed != 1 {
        bail!("selected Continue control changed before ownership disposition")
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','control.dispositioned_after_failure','control',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), id,
            serde_json::json!({
                "attempt_id":attempt,
                "reason":reason,
                "recovery_required":recovery_required,
                "workspace_id":workspace_id,
            }).to_string(), now,
        ],
    )?;
    if let Some(workspace_id) = &workspace_id {
        crate::scheduler::record_workspace_reservation_recovery_in(
            tx,
            attempt,
            Some(task),
            workspace_id,
            "selected control encountered uncertain repository ownership",
            serde_json::json!({
                "stage":"control_disposition",
                "control_id":id,
                "reason":reason,
            }),
        )?;
    }
    restore_paused_attention_after_refusal(tx, task, attempt, &now)?;
    let mut outcome = serde_json::json!({
        "action":if recovery_required {"control_workspace_recovery_required"} else {"control_rejected"},
        "control_id":id,"attempt_id":attempt,"reason":reason,
    });
    if let Some(recovery_id) = coordinator_failure {
        outcome["recovery_id"] = serde_json::json!(recovery_id);
        outcome["public_resolution"] = serde_json::json!("resolve_recovery");
    }
    Ok(outcome)
}

pub(super) fn process_continue_control(
    app: &Application,
    control: &ControlObservation,
    task: &str,
    before_restart_refusal: impl FnOnce(),
) -> Result<Option<serde_json::Value>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    match finish_continue_with_restart_hold(app, control, task) {
        Ok(Some(ContinueRefusal::Ownership(disposition))) => Ok(Some(disposition)),
        Ok(Some(ContinueRefusal::Stale(reason))) => Ok(Some(serde_json::json!({
            "action":"continue_rejected","control_id":id,"attempt_id":attempt,"reason":reason,
        }))),
        Ok(None) => Ok(Some(serde_json::json!({
            "action":"continued","control_id":id,"attempt_id":attempt,
        }))),
        Err(error) => {
            let reason = format!("{error:#}");
            if !reason.starts_with("restart hold release") {
                return Err(error);
            }
            before_restart_refusal();
            let mut connection = app.store.lock()?;
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(target) = control.current_for_failure(&tx)? else {
                return Ok(None);
            };
            let mut payload = control_failure_payload(
                target.payload,
                &reason,
                "Resolve the restart hold before requesting Continue again.",
            );
            payload.insert("reason".into(), reason.as_str().into());
            payload.insert("restart_hold_retained".into(), true.into());
            let now = Utc::now().to_rfc3339();
            let changed = tx.execute(
                "UPDATE controls SET state='rejected',payload_json=?1,updated_at=?2 WHERE id=?3",
                params![serde_json::to_string(&payload)?, now, id],
            )?;
            if changed != 1 {
                return Ok(None);
            }
            tx.execute(
                "UPDATE attempts SET status='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, attempt],
            )?;
            tx.execute(
                "UPDATE tasks SET attention='restart_parked',updated_at=?1 WHERE id=?2",
                params![now, target.task_id],
            )?;
            tx.commit()?;
            Ok(Some(serde_json::json!({
                "action":"continue_rejected","control_id":id,"attempt_id":attempt,
                "reason":reason,"restart_hold_retained":true,
            })))
        }
    }
}

fn finish_continue_with_restart_hold(
    app: &Application,
    control: &ControlObservation,
    task: &str,
) -> Result<Option<ContinueRefusal>> {
    let id = control.id.as_str();
    let attempt = control.attempt.as_str();
    let mut connection = app.store.admission_connection()?;
    let read = connection.transaction()?;
    let access =
        task_access::InspectedGrant::read(&read, &app.store.compatibility_bundles, attempt)?;
    read.commit()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = Utc::now().to_rfc3339();
    let (expected_version, lifecycle, attention, status, phase, archived, materialization):
        (i64, String, String, String, String, bool, Option<String>) = tx.query_row(
        "SELECT c.expected_version,t.lifecycle,t.attention,a.status,a.phase,t.archived_at IS NOT NULL,
                json_extract(c.payload_json,'$.rework_materialization')
         FROM controls c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE c.id=?1 AND c.attempt_id=?2 AND a.task_id=?3 AND c.kind='continue'
           AND c.state IN ('requested','draining') AND c.payload_json=?4 AND c.updated_at=?5",
        params![id, attempt, task, control.payload_text(), control.updated_at],
        |row| {
            Ok((
                row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,
                row.get(4)?, row.get(5)?, row.get(6)?,
            ))
        },
    )?;
    let version: i64 = tx.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![task],
        |row| row.get(0),
    )?;
    let latest_attempt: bool = tx.query_row(
        "SELECT id=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC LIMIT 1)
         FROM attempts WHERE id=?1",
        params![attempt, task],
        |row| row.get(0),
    )?;
    let rework: Option<(String, bool)> = tx
        .query_row(
            "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
         FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let manager_control_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
         AND kind IN ('manager_stop','manager_change')
         AND state NOT IN ('finished','cancelled','superseded','rejected'))",
        params![attempt],
        |row| row.get(0),
    )?;
    let original_attention = if attention == "none" && status == "held" {
        "paused"
    } else {
        &attention
    };
    let ordinary = crate::workflow::ordinary_control_allowed(
        &lifecycle,
        original_attention,
        Some(&status),
        Some(&phase),
        rework
            .as_ref()
            .map(|(state, pending)| (state.as_str(), *pending)),
        manager_control_active,
        "continue",
    );
    let parked = crate::workflow::restart_hold_continue_allowed(
        &tx,
        task,
        attempt,
        &lifecycle,
        &attention,
        &status,
        &phase,
        rework
            .as_ref()
            .map(|(state, pending)| (state.as_str(), *pending)),
        manager_control_active,
    )?;
    let reserved_route: Option<(String, String, String, String, i64, String)> = tx
        .query_row(
            "SELECT json_extract(route.detail_json,'$.rejection_event_id'),route.entity_id,
                    json_extract(route.detail_json,'$.role_generation_id'),
                    json_extract(route.detail_json,'$.transcript_epoch'),
                    json_extract(route.detail_json,'$.resume_count'),route.operation_id
             FROM audit_events route JOIN controls control ON control.requested_operation_id=route.operation_id
             WHERE control.id=?1 AND route.event_code='session.resume.fresh_route.reserved'",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
        )
        .optional()?;
    let reserved_fresh_route =
        if let Some((rejection, session, generation, epoch, count, operation)) = reserved_route {
            crate::workflow::fresh_route_authorized(
                &tx,
                &app.store.compatibility_bundles,
                &rejection,
                &session,
                &generation,
                &epoch,
                count,
                attempt,
                task,
                Some(&operation),
            )?
        } else {
            false
        };
    let claim_unknown: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM claims WHERE attempt_id=?1 AND state='unknown')",
        params![attempt],
        |row| row.get(0),
    )?;
    if claim_unknown {
        let disposition = disposition_continue_ownership_in(
            &tx,
            id,
            task,
            attempt,
            "control cannot normalize task or attempt while repository claim ownership is unknown",
            None,
        )?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Ownership(disposition)));
    }
    let unresolved_recovery: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')",
        params![attempt],
        |row| row.get(0),
    )?;
    if unresolved_recovery {
        let coordinator_failure = open_coordinator_failure(&tx, attempt)?;
        let disposition = disposition_continue_ownership_in(
            &tx,
            id,
            task,
            attempt,
            "continue cannot normalize task or attempt while unresolved recovery evidence remains",
            coordinator_failure
                .as_ref()
                .map(|(recovery_id, _, _)| recovery_id.as_str()),
        )?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Ownership(disposition)));
    }
    let retired = crate::workflow::checkout_authorization_problem(&tx, task)?.is_some();
    let restart = access.manual_restart_allowed(&tx, &app.store.compatibility_bundles)?;
    let eligible = !retired
        && version == expected_version + 1
        && !archived
        && latest_attempt
        && match (&rework, &materialization) {
            (None, None) => true,
            (Some(_), Some(pin)) if matches!(attention.as_str(), "none" | "restart_parked") => {
                crate::workflow::target_admission::materialization_pin(&tx, task, attempt)?.as_ref()
                    == Some(pin)
            }
            _ => false,
        }
        && restart != Some(false)
        && !crate::workflow::pending_continue(&tx, attempt, Some(id))?
        && crate::store::failure_stop_fence(&tx, attempt)? != Some(false)
        && (!matches!(phase.as_str(), "awaiting_review" | "review_running")
            || crate::workflow::single_agent_review_continue_allowed(&tx, attempt, Some(id))?)
        && (ordinary
            || parked
            || (materialization.is_some()
                && crate::workflow::paused_agent_rework(
                    Some(&status),
                    Some(&phase),
                    rework
                        .as_ref()
                        .map(|(state, pending)| (state.as_str(), *pending)),
                    manager_control_active,
                ))
            || (rework.is_none()
                && !manager_control_active
                && restart == Some(true)
                && crate::workflow::task_pause_control_matches(&tx, attempt, "continue")?)
            || (reserved_fresh_route
                && rework.is_none()
                && !manager_control_active
                && attention == "none"
                && status == "needs_input"
                && lifecycle == "in_progress"));
    if !eligible {
        let reason = if retired {
            crate::domain::ORIGINAL_FOLDER_RETIRED
        } else {
            "Continue control is stale or no longer eligible for this attempt"
        };
        tx.execute(
            "UPDATE controls SET state='rejected',payload_json=json_set(payload_json,'$.reason',?1),updated_at=?2 WHERE id=?3",
            params![reason, now, id],
        )?;
        restore_paused_attention_after_refusal(&tx, task, attempt, &now)?;
        tx.commit()?;
        return Ok(Some(ContinueRefusal::Stale(reason)));
    }
    require_continue_ownership(&tx, attempt)?;
    if rework.is_none() {
        crate::store::Store::release_restart_hold_for_fresh_dispatch_in(
            &tx,
            attempt,
            "human_continue",
            &now,
        )?;
        require_continue_ownership(&tx, attempt)?;
    }
    finish_control_in_transaction(&tx, id, task, attempt, "none", "running", None, None, &now)?;
    tx.commit()?;
    Ok(None)
}
