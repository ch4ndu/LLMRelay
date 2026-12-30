use super::{
    probe_refused, resume_failure_has_current_replacement_authority, start, target_admission,
    task_access, task_execution_retirement_problem, task_family, task_workspace_mode,
    SINGLE_AGENT_SLOT,
};
use crate::store::Store;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) fn ordinary_control_allowed(
    lifecycle: &str,
    attention: &str,
    attempt_status: Option<&str>,
    attempt_phase: Option<&str>,
    rework: Option<(&str, bool)>,
    manager_control_active: bool,
    action: &str,
) -> bool {
    if manager_control_active || matches!(lifecycle, "done" | "cancelled" | "backlog") {
        return false;
    }
    if lifecycle == "ready" {
        return action == "run_next";
    }
    let Some(status) = attempt_status else {
        return false;
    };
    if matches!(attempt_phase, Some("needs_input" | "exception_review")) {
        return matches!(action, "cancel" | "pause_now" | "pause_after_role")
            && !matches!(status, "done" | "failed" | "cancelled")
            && rework.is_none();
    }
    if matches!(attempt_phase, Some("awaiting_review" | "review_running")) {
        if rework.is_some()
            || !matches!(lifecycle, "in_progress" | "awaiting_review")
            || matches!(status, "done" | "cancelled" | "failed")
        {
            return false;
        }
        return match action {
            "pause_now" | "pause_after_role" | "cancel" => true,
            // Only an undelivered review can continue; callers also check its
            // exact database evidence before offering or releasing this hold.
            "continue" => {
                attempt_phase == Some("awaiting_review")
                    && lifecycle == "in_progress"
                    && attention == "paused"
                    && status == "held"
            }
            _ => false,
        };
    }
    // Single agent resume and result decisions have typed commands. Initial
    // Continue after preparation also requires the database-backed check below.
    if matches!(
        attempt_phase,
        Some("agent_execution" | "result_submitted" | "awaiting_checks" | "awaiting_human")
    ) {
        return action == "cancel"
            && !rework.is_some_and(|(_, cancellation_pending)| cancellation_pending)
            && !matches!(status, "done" | "cancelled" | "failed");
    }
    if !matches!(
        attempt_phase,
        Some(
            "planning"
                | "plan_review"
                | "awaiting_plan_approval"
                | "awaiting_implementation_authorization"
                | "implementation"
                | "code_review"
                | "checks"
                | "final_review"
                | "manager_handoff"
                | "awaiting_human_review"
        )
    ) {
        return false;
    }
    if let Some((state, cancellation_pending)) = rework {
        if cancellation_pending {
            return false;
        }
        let permitted = match state {
            "reserved" | "materializing" => {
                matches!(action, "pause_now" | "pause_after_role" | "cancel")
            }
            "paused" | "recovery_required" => matches!(
                action,
                "continue" | "pause_now" | "pause_after_role" | "cancel"
            ),
            _ => false,
        };
        return permitted && !matches!(status, "done" | "cancelled" | "failed");
    }
    if matches!(status, "done" | "cancelled" | "failed") {
        return action == "retry" && rework.is_none();
    }
    match action {
        "pause_now" | "pause_after_role" | "cancel" => true,
        "continue" => {
            (attention == "paused"
                || (attention == "none" && status == "running")
                || (attention == "needs_input"
                    && status == "running"
                    && attempt_phase == Some("planning")))
                && lifecycle != "awaiting_review"
                && !matches!(
                    attempt_phase,
                    Some(
                        "awaiting_plan_approval"
                            | "awaiting_implementation_authorization"
                            | "plan_review"
                            | "code_review"
                            | "final_review"
                    )
                )
        }
        "retry" => attention == "needs_input" && lifecycle != "awaiting_review",
        "run_next" => attention == "paused" && lifecycle != "awaiting_review",
        _ => false,
    }
}

/// The state in which a published Single agent repair may continue. Callers
/// must also hold its materialization pin, which proves the publication.
pub(crate) fn paused_agent_rework(
    attempt_status: Option<&str>,
    attempt_phase: Option<&str>,
    rework: Option<(&str, bool)>,
    manager_control_active: bool,
) -> bool {
    !manager_control_active
        && attempt_status == Some("held")
        && attempt_phase == Some("agent_execution")
        && rework == Some(("paused", false))
}

pub(crate) fn single_agent_review_continue_allowed(
    _connection: &Connection,
    _attempt_id: &str,
    _except_control_id: Option<&str>,
) -> Result<bool> {
    Ok(false)
}

pub(crate) fn restart_hold_continue_allowed(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
    lifecycle: &str,
    attention: &str,
    attempt_status: &str,
    attempt_phase: &str,
    rework: Option<(&str, bool)>,
    manager_control_active: bool,
) -> Result<bool> {
    // A parked restart uses ordinary Continue's phase and human gates; its
    // process and candidate safety checks remain at hold release.
    if attention != "restart_parked"
        || attempt_status != "restart_parked"
        || rework.is_some()
        || !ordinary_control_allowed(
            lifecycle,
            "paused",
            Some("running"),
            Some(attempt_phase),
            None,
            manager_control_active,
            "continue",
        )
    {
        return Ok(false);
    }
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM restart_candidates
             WHERE task_id=?1 AND attempt_id=?2
               AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))",
            params![task_id, attempt_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

pub(crate) fn pending_continue(
    connection: &Connection,
    attempt_id: &str,
    except_control_id: Option<&str>,
) -> Result<bool> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind='continue'
             AND state NOT IN ('rejected','finished','cancelled','superseded')
             AND (?2 IS NULL OR id!=?2))",
            params![attempt_id, except_control_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

/// The generic Continue action cannot restart a writer conversation. It may
/// release a paused decision or check, which will pass through its normal
/// coordinator gates again. A started writer uses the typed Resume action.
pub(crate) fn task_pause_control_allowed(
    connection: &Connection,
    attempt: &str,
    action: &str,
) -> Result<bool> {
    Ok(task_pause_control_matches(connection, attempt, action)?
        && (action == "pause_now"
            || task_access::restart_allowed_in(connection, attempt, false)? == Some(true)))
}

pub(crate) fn task_pause_control_matches(
    connection: &Connection,
    attempt: &str,
    action: &str,
) -> Result<bool> {
    if !matches!(action, "pause_now" | "continue") {
        return Ok(false);
    }
    let eligible: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_access_grants g
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE a.id=?1 AND t.id=g.task_id AND g.state IN ('active','revoked')
           AND t.lifecycle='in_progress' AND t.archived_at IS NULL
           AND NOT EXISTS (SELECT 1 FROM controls WHERE attempt_id=a.id
             AND kind IN ('pause_now','cancel','manager_stop','manager_change')
             AND state NOT IN ('finished','cancelled','superseded','rejected'))
           AND ((?2='pause_now' AND a.status='running'
                 AND a.phase IN ('agent_execution','result_submitted','awaiting_checks'))
             OR (?2='continue' AND a.status='held' AND a.phase IN
                 ('result_submitted','awaiting_checks','awaiting_plan_approval',
                  'awaiting_implementation_authorization','plan_review','code_review','final_review')
                 AND (t.attention='paused' OR (t.attention='none' AND EXISTS(
                    SELECT 1 FROM controls WHERE attempt_id=a.id AND kind='continue' AND state='requested'))))))",
        params![attempt,action], |row| row.get(0),
    )?;
    Ok(eligible)
}

pub(super) fn prepared_single_agent_continue_allowed(
    connection: &Connection,
    task_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    if task_execution_retirement_problem(connection, task_id)?.is_some() {
        return Ok(false);
    }
    let definition = connection.query_row("SELECT definition_id FROM workflow_run_bindings WHERE attempt_id=?1 AND family='single_agent'",[attempt_id],|row|row.get::<_,String>(0)).optional()?;
    let Some(definition) = definition else {
        return Ok(false);
    };
    if probe_refused(connection, attempt_id)? {
        return Ok(false);
    }
    let definition = crate::workflow_resources::single_agent_definition(
        crate::workflow_resources::preset_for_definition(&definition)?,
    )?;
    // A held workspace is not resume authority. Only a never-started run with
    // its exact ready workspace and known claim can take this initial start.
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN workflow_run_bindings b ON b.attempt_id=a.id AND b.family='single_agent'
             JOIN workflow_run_profiles rp ON rp.attempt_id=a.id AND rp.slot_key=?3
             JOIN profile_admissions pa ON pa.id=rp.admission_id
             JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
             JOIN claims claim ON claim.attempt_id=a.id AND claim.task_id=t.id
               AND claim.repository_identity=w.repository_identity AND claim.state='running'
             WHERE t.id=?1 AND a.id=?2 AND t.archived_at IS NULL
               AND t.lifecycle='in_progress' AND t.attention='paused'
               AND a.status='held' AND a.phase='agent_execution'
               AND a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
               AND b.definition_state='available' AND b.definition_hash=?4
               AND pa.profile_revision_id=rp.profile_revision_id
               AND pa.execution_config_revision_id=b.execution_config_revision_id
               AND (pa.state='activated' OR (pa.state='pending' AND pa.probe_task_id=t.id))
               AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM execution_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id AND state!='running')
               AND NOT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=a.id AND state!='ready')
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
                 AND state NOT IN ('finished','cancelled','superseded','rejected'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
               AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=a.id
                 AND state NOT IN ('completed','cancelled'))
               AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
                 AND state NOT IN ('resumed','released_fresh_dispatch','cancelled')))",
            params![
                task_id,
                attempt_id,
                SINGLE_AGENT_SLOT,
                definition.hash()
            ],
            |row| row.get(0),
        )
        .map_err(Into::into)
}

pub(crate) fn ordinary_control_policy(
    connection: &Connection,
    task_id: &str,
    attempt_id: Option<&str>,
) -> Result<Vec<String>> {
    let task: Option<(String, String, bool)> = connection
        .query_row(
            "SELECT lifecycle,attention,archived_at IS NOT NULL FROM tasks WHERE id=?1",
            params![task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((lifecycle, attention, archived)) = task else {
        return Ok(Vec::new());
    };
    if archived
        || lifecycle == "ending"
        || (lifecycle == "ready"
            && (task_access::has_grant(connection, task_id)?
                || start::pending(connection, task_id)?))
    {
        return Ok(Vec::new());
    }
    let (status, phase, rework, manager_control_active) = if let Some(attempt_id) = attempt_id {
        let current: Option<(String, String)> = connection
            .query_row(
                "SELECT status,phase FROM attempts WHERE id=?1 AND task_id=?2
             AND id=(SELECT id FROM attempts WHERE task_id=?2 ORDER BY created_at DESC LIMIT 1)",
                params![attempt_id, task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let rework = connection.query_row(
            "SELECT state,COALESCE(json_extract(result_json,'$.cancellation_pending'),0)
             FROM rework_intents WHERE new_attempt_id=?1 AND state NOT IN ('completed','cancelled')",
            params![attempt_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        ).optional()?;
        let manager_control_active: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1
             AND kind IN ('manager_stop','manager_change')
             AND state NOT IN ('finished','cancelled','superseded','rejected'))",
            params![attempt_id],
            |row| row.get(0),
        )?;
        (
            current.as_ref().map(|(status, _)| status.clone()),
            current.map(|(_, phase)| phase),
            rework,
            manager_control_active,
        )
    } else {
        (None, None, None, false)
    };
    let mut controls: Vec<String> = [
        "continue",
        "run_next",
        "pause_after_role",
        "pause_now",
        "retry",
        "cancel",
    ]
    .into_iter()
    .filter(|action| {
        ordinary_control_allowed(
            &lifecycle,
            &attention,
            status.as_deref(),
            phase.as_deref(),
            rework
                .as_ref()
                .map(|(state, pending)| (state.as_str(), *pending)),
            manager_control_active,
            action,
        )
    })
    .map(str::to_owned)
    .collect();
    if attention == "restart_parked"
        && status.as_deref() == Some("restart_parked")
        && rework.is_none()
    {
        controls.retain(|control| control != "continue");
    }
    if let (Some(attempt_id), Some(status), Some(phase)) =
        (attempt_id, status.as_deref(), phase.as_deref())
    {
        if restart_hold_continue_allowed(
            connection,
            task_id,
            attempt_id,
            &lifecycle,
            &attention,
            status,
            phase,
            rework
                .as_ref()
                .map(|(state, pending)| (state.as_str(), *pending)),
            manager_control_active,
        )? {
            controls.push("continue".to_owned());
        }
    }
    if let Some(attempt_id) = attempt_id {
        if matches!(phase.as_deref(), Some("awaiting_review" | "review_running"))
            && !single_agent_review_continue_allowed(connection, attempt_id, None)?
        {
            controls.retain(|control| control != "continue");
        }
        if prepared_single_agent_continue_allowed(connection, task_id, attempt_id)?
            || (paused_agent_rework(
                status.as_deref(),
                phase.as_deref(),
                rework
                    .as_ref()
                    .map(|(state, pending)| (state.as_str(), *pending)),
                manager_control_active,
            ) && target_admission::published_continue_allowed(connection, task_id, attempt_id)?)
        {
            controls.push("continue".to_owned());
        }
        if rework.is_none() && !manager_control_active {
            for action in ["pause_now", "continue"] {
                if !controls.iter().any(|c| c == action)
                    && task_pause_control_allowed(connection, attempt_id, action)?
                {
                    controls.push(action.to_owned());
                }
            }
        }
        if attention == "resume_failed"
            && lifecycle == "in_progress"
            && task_family(connection, task_id)? == crate::domain::WorkflowFamily::Trip
            && task_workspace_mode(connection, task_id)?
                == crate::domain::WorkspaceMode::MainCheckout
            && resume_failure_has_current_replacement_authority(connection, task_id, attempt_id)?
        {
            controls.push("continue".to_owned());
        }
        if crate::store::failure_stop_fence(connection, attempt_id)? == Some(false) {
            controls.retain(|control| !matches!(control.as_str(), "continue" | "run_next"));
        }
        if (phase.as_deref() == Some("agent_execution") && probe_refused(connection, attempt_id)?)
            || Store::has_resume_conflict(connection, attempt_id)?
        {
            controls
                .retain(|control| !matches!(control.as_str(), "continue" | "run_next" | "retry"));
        }
        if pending_continue(connection, attempt_id, None)? {
            controls.retain(|control| control != "continue");
        }
        if crate::review::ordinary_code_review_cap_reached(connection, attempt_id)?
            || crate::review::unanswered_ordinary_review(connection, attempt_id)?.is_some()
        {
            controls
                .retain(|control| !matches!(control.as_str(), "continue" | "run_next" | "retry"));
        }
        if crate::store::provider_failure_hold_in_attempt(connection, attempt_id)?.is_some()
            || (phase.as_deref() == Some("checks")
                && matches!(
                    crate::checks::retry_run(connection, attempt_id)?,
                    Some((_, false))
                ))
        {
            controls.retain(|control| control != "retry");
        }
    }
    if task_execution_retirement_problem(connection, task_id)?.is_some() {
        controls.retain(|control| {
            matches!(
                control.as_str(),
                "cancel" | "pause_now" | "pause_after_role"
            )
        });
    }
    Ok(controls)
}
