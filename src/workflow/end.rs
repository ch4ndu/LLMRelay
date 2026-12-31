use crate::domain::{
    EndChoice, EndDependent, EndPhase, HumanCommand, OperationResult, ProcessGenerationAnchor,
    TaskEndDto,
};
use crate::operations::Application;
use crate::store::{json_hash, ResumeConflict, ResumeHold, Store};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{json, Value};

pub(crate) fn blocks_attempt(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=?1)",
        [attempt],
        |row| row.get(0),
    )?)
}

pub(crate) fn hold_interrupted(db: &Connection, now: &str) -> Result<()> {
    db.execute("UPDATE task_ends SET phase='held',updated_at=?1,
        reason='Stopping was interrupted. Check the task and retry End to verify its sessions and workspace.'
        WHERE phase='stopping'", [now])?;
    Ok(())
}

// Restore confirms one subject at a time. End keeps the claim until a reviewed retry.
pub(super) fn confirm_restored_subject(
    tx: &Transaction<'_>,
    task: &str,
    attempt: &str,
    recovery: &str,
    now: &str,
) -> Result<()> {
    let (owner, end_id): (String, String) = tx.query_row(
        "SELECT e.task_id,e.end_id FROM task_end_attempts ea
         JOIN task_ends e ON e.task_id=ea.task_id
         JOIN attempts a ON a.id=ea.attempt_id AND a.task_id=?3
         JOIN tasks t ON t.id=e.task_id AND t.version=e.version AND t.lifecycle='ending'
         JOIN recovery_records r ON r.attempt_id=ea.attempt_id
         JOIN recovery_records h ON h.id='database-restore-hold' AND h.state='attention_required'
         WHERE ea.attempt_id=?1 AND ea.phase='held' AND r.id=?2 AND r.state='attention_required'
           AND ((json_extract(r.detail_json,'$.kind') IN ('database_restore_claim','database_restore_freeze',
                  'database_restore_session','database_restore_check')
                AND json_extract(r.detail_json,'$.operation_id')=json_extract(h.detail_json,'$.operation_id'))
             OR (json_type(r.detail_json,'$.kind') IS NULL AND json_type(r.detail_json,'$.observation')='text'
                 AND json_extract(r.detail_json,'$.replacement_allowed')=0 AND EXISTS(
                   SELECT 1 FROM recovery_records current_restore
                   WHERE current_restore.attempt_id=r.attempt_id
                     AND json_extract(current_restore.detail_json,'$.operation_id')=json_extract(h.detail_json,'$.operation_id')
                     AND ((json_extract(current_restore.detail_json,'$.kind')='database_restore_session'
                           AND current_restore.session_id=r.session_id
                           AND current_restore.process_identity_json IS r.process_identity_json
                           AND json_type(r.detail_json,'$.role_generation_id') IS NULL
                           AND json_type(r.detail_json,'$.transcript_epoch') IS NULL)
                       OR (json_extract(current_restore.detail_json,'$.kind')='database_restore_check'
                           AND r.session_id IS NULL AND json_extract(current_restore.detail_json,'$.check_id')
                             =json_extract(r.detail_json,'$.check_id'))))))",
        params![attempt, recovery, task], |r| Ok((r.get(0)?, r.get(1)?)),
    ).optional()?.context("End owns this attempt. Check the current restore record or retry End.")?;
    if crate::workspace::cleanup::replacement_protected(tx, &owner)? {
        bail!("Review the linked replacement before retrying End.");
    }
    tx.execute(
        "UPDATE recovery_records SET detail_json=json_set(detail_json,'$.held_end_id',?2)
        WHERE id=?1",
        params![recovery, end_id],
    )?;
    // A preparation attempt can belong to a different task than the one being ended.
    if owner == task {
        tx.execute(
            "UPDATE task_ends SET version=version+1,updated_at=?2 WHERE task_id=?1",
            params![task, now],
        )?;
    }
    Ok(())
}

pub(super) fn invalidate_queue(tx: &Transaction<'_>, task: &str, now: &str) -> Result<()> {
    tx.execute(
        "UPDATE tasks SET lifecycle='backlog',attention='none',ready_at=NULL WHERE id=?1",
        [task],
    )?;
    tx.execute(
        "UPDATE task_workflow_selections SET admission_state='draft',admitted_task_version=NULL,
        admission_reason=NULL,updated_at=?2 WHERE task_id=?1",
        params![task, now],
    )?;
    Ok(())
}

fn dependents(db: &Connection, task: &str) -> Result<Vec<EndDependent>> {
    let mut statement = db.prepare_cached(
        "WITH RECURSIVE affected(id) AS (
            SELECT task_id FROM task_dependencies WHERE depends_on_task_id=?1
            UNION SELECT d.task_id FROM task_dependencies d JOIN affected a ON a.id=d.depends_on_task_id
         )
         SELECT t.id,t.title,t.version,EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id)
         FROM affected JOIN tasks t ON t.id=affected.id ORDER BY t.id")?;
    let rows = statement.query_map([task], |r| {
        Ok(EndDependent {
            task_id: r.get(0)?,
            title: r.get(1)?,
            version: r.get(2)?,
            started: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Review binds choices and affected work. Output and heartbeat updates do not invalidate it.
fn scope(db: &Connection, task: &str, affected: &[EndDependent]) -> Result<String> {
    if crate::workspace::cleanup::replacement_protected(db, task)? {
        bail!("Review the linked replacement before ending this task.");
    }
    let acceptance = super::task_access::accepted_result(db)?.identity;
    let binding: String = db.prepare_cached(
        &format!(
            "SELECT json_array(t.id,t.version,t.lifecycle,t.archived_at,t.project_id,t.title,t.description,
            t.acceptance_criteria_json,t.role_overrides_json,p.repository_identity,p.repository_path,
            p.base_revision,s.workspace_mode,s.selection_hash,s.selection_revision,e.end_id,e.choice,
            (SELECT start_id FROM task_start_requests WHERE task_id=t.id),
            (SELECT json_group_array(json_array(c.id,c.attempt_id,c.repository_identity,c.separate_workspace)
                ORDER BY c.id) FROM claims c WHERE c.task_id=t.id),
            (SELECT json_group_array(json_array(o.attempt_id,o.generation,o.branch,o.head,o.state)
                ORDER BY o.attempt_id) FROM task_branch_owners o WHERE o.task_id=t.id),
            (SELECT json_group_array(json_array(g.id,g.attempt_id,g.role,g.lane_id,s.id,s.transcript_epoch)
                ORDER BY g.id,s.id) FROM role_generations g JOIN attempts a ON a.id=g.attempt_id
                LEFT JOIN sessions s ON s.role_generation_id=g.id WHERE a.task_id=t.id),
            (SELECT id FROM task_access_grants WHERE task_id=t.id AND state IN ('queued','active')),
            (SELECT json_group_array(json_array(a.id,a.parent_attempt_id,a.base_revision,a.candidate_hash,
                a.accepted_snapshot_id,{acceptance},w.id,w.repository_identity,w.path,w.base_revision)
                ORDER BY a.created_at,a.rowid) FROM attempts a LEFT JOIN workspaces w ON w.attempt_id=a.id
                WHERE a.task_id=t.id),
            (SELECT json_group_array(json_array(r.id,q.role,q.attempt_id,q.fixture_project_id,q.workspace_path)
                ORDER BY r.id,q.role) FROM trip_runtime_admissions r JOIN trip_runtime_probes q ON q.admission_id=r.id
                WHERE r.task_id=t.id),
            (SELECT json_group_array(depends_on_task_id ORDER BY depends_on_task_id)
                FROM task_dependencies WHERE task_id=t.id))
         FROM tasks t JOIN projects p ON p.id=t.project_id
         LEFT JOIN task_workflow_selections s ON s.task_id=t.id
         LEFT JOIN task_ends e ON e.task_id=t.id WHERE t.id=?1"
        ))?.query_row([task], |r| r.get(0))?;
    json_hash(&(binding, affected))
}

fn resume_conflicts(db: &Connection, task: &str, fenced: bool) -> Result<Vec<ResumeConflict>> {
    let mut attempts = db.prepare_cached(
        "SELECT id FROM attempts WHERE task_id=?1 AND (NOT ?2 OR id IN
           (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1))",
    )?;
    let mut conflicts = Vec::new();
    for attempt in attempts.query_map(params![task, fenced], |r| r.get::<_, String>(0))? {
        conflicts.extend(Store::resume_conflicts(db, &attempt?, None)?);
    }
    Ok(conflicts)
}

pub(super) fn projection(db: &Connection, task: &str) -> Result<TaskEndDto> {
    let accepted = super::task_access::accepted_result(db)?.accepted;
    let original = super::uses_original_folder(db, task)?;
    let mut record = db.prepare_cached(
        &format!(
            "WITH RECURSIVE accepted_branch AS (
            SELECT o.task_id FROM task_branch_owners o JOIN claims c ON c.attempt_id=o.attempt_id
            JOIN attempts a ON a.id=o.attempt_id AND a.task_id=o.task_id AND a.status='done'
            JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.complete=1
            JOIN sealed_local_candidates r ON r.attempt_id=a.id AND r.candidate_hash=s.manifest_hash
            WHERE o.task_id=?1 AND o.state='owned' AND c.task_id=o.task_id AND c.state='running'
              AND s.workspace_id=o.workspace_id AND s.candidate_head=o.head AND s.manifest_hash=a.candidate_hash
              AND {accepted}),
         -- Request changes can carry the parent's review snapshot into the child.
         review_lineage(attempt_id,source_id,successor) AS (
            SELECT a.id,NULL,NULL FROM attempts a JOIN tasks t ON t.id=a.task_id
            JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
            JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
            WHERE t.id=?1 AND t.lifecycle IN ('in_progress','awaiting_review','ending')
              AND a.status='running' AND a.human_acceptance_at IS NULL
              AND a.rowid=(SELECT max(rowid) FROM attempts WHERE task_id=t.id)
              AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=t.id
                  AND operation_kind='pull_request_v5')
            UNION
            SELECT parent.id,i.snapshot_id,child.id FROM review_lineage l
            JOIN rework_intents i ON i.new_attempt_id=l.attempt_id AND i.state='completed'
            JOIN attempts child ON child.id=i.new_attempt_id AND child.parent_attempt_id=i.parent_attempt_id
            JOIN attempts parent ON parent.id=i.parent_attempt_id AND parent.task_id=child.task_id
            JOIN task_branch_owners prior ON prior.attempt_id=parent.id AND prior.state='retained'
            JOIN task_branch_owners next ON next.attempt_id=child.id AND next.parent=parent.id
              AND next.task_id=prior.task_id AND next.branch=prior.branch
            JOIN workspaces w ON w.id=next.workspace_id AND w.worktree_head=prior.head
            WHERE parent.task_id=?1 AND parent.status='reworked' AND parent.human_acceptance_at IS NULL
              AND parent.accepted_snapshot_id=i.snapshot_id
              AND json_extract(CASE WHEN json_valid(i.result_json) THEN i.result_json END,'$.claim_transferred')=1
         ),
         reviewed AS (
            SELECT a.id,l.successor,s.id AS snapshot FROM review_lineage l JOIN attempts a ON a.id=l.attempt_id
            JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=a.task_id
            JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.kind='accepted'
              AND s.complete=1 AND s.workspace_id=o.workspace_id AND s.candidate_head=o.head
              AND s.original_base=a.base_revision AND s.workspace_hash=s.manifest_hash
              AND s.manifest_hash=a.candidate_hash
            JOIN local_review_rounds r ON r.attempt_id=a.id AND r.commit_oid=o.head AND r.candidate_hash=a.candidate_hash
            JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='complete' AND f.result_snapshot_id=r.snapshot_id
            JOIN snapshots candidate ON candidate.id=r.snapshot_id AND candidate.kind='candidate'
              AND candidate.attempt_id=a.id AND candidate.complete=1 AND candidate.workspace_id=o.workspace_id
              AND candidate.candidate_head=o.head AND candidate.manifest_hash=r.candidate_hash
              AND candidate.workspace_hash=r.candidate_hash
            WHERE a.phase='awaiting_human_review' AND (l.source_id=s.id OR (l.source_id IS NULL
              AND EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND lifecycle IN ('awaiting_review','ending'))))
              AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=a.id AND snapshot_id IS NULL)
         )
         SELECT t.version,e.phase,e.reason,e.choice,e.end_id,e.draft_id,
            (SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1),
            (SELECT count(*) FROM workspaces w JOIN attempts a ON a.id=w.attempt_id WHERE a.task_id=t.id),
            CASE WHEN p.internal_purpose IS NOT NULL OR EXISTS(SELECT 1 FROM profile_admissions WHERE probe_task_id=t.id)
                  OR EXISTS(SELECT 1 FROM single_agent_admission_challenges WHERE task_id=t.id)
                  OR EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id AND setup_operation_id IS NOT NULL)
                 THEN 'Use Project setup to manage this check.'
                 WHEN (t.lifecycle='done' OR EXISTS(SELECT 1 FROM workflow_result_bindings b JOIN attempts a
                    ON a.id=b.attempt_id WHERE a.task_id=t.id AND b.state='accepted')
                    OR EXISTS(SELECT 1 FROM attempts a WHERE a.task_id=t.id AND {accepted})
                    OR EXISTS(SELECT 1 FROM attempts a WHERE a.task_id=t.id AND a.accepted_snapshot_id IS NOT NULL
                      AND NOT EXISTS(SELECT 1 FROM reviewed r WHERE r.snapshot=a.accepted_snapshot_id
                        AND (r.id=a.id OR (r.successor=a.id AND a.phase!='awaiting_human_review')))))
                    AND NOT EXISTS(SELECT 1 FROM accepted_branch)
                    AND NOT EXISTS(SELECT 1 FROM rework_intents ri
                      JOIN attempts child ON child.id=ri.new_attempt_id AND child.task_id=t.id
                      JOIN operation_receipts op ON op.operation_id=ri.operation_id AND op.actor_key=t.id
                        AND op.operation_kind='pull_request_v5' AND json_extract(op.result_json,'$.state')='rework'
                        AND json_extract(op.result_json,'$.target.attempt_id')=ri.parent_attempt_id
                      JOIN claims c ON c.task_id=t.id AND c.state='running'
                        AND c.attempt_id IN (ri.parent_attempt_id,child.id)
                      WHERE child.rowid=(SELECT max(rowid) FROM attempts WHERE task_id=t.id)
                        AND child.human_acceptance_at IS NULL)
                 THEN 'This result has already been accepted.'
                 WHEN t.archived_at IS NOT NULL THEN 'Restore the task before ending it.'
                 WHEN EXISTS(SELECT 1 FROM recipe_schedule_fires WHERE task_id=t.id AND authorization_id IS NOT NULL
                    AND outcome IN ('reserved','running','stop_requested','recovery_required'))
                 THEN 'Stop and reconcile the scheduled run first.'
                 WHEN t.lifecycle NOT IN ('backlog','ready','in_progress','awaiting_review','ending','done')
                   OR (t.lifecycle='ending' AND e.end_id IS NULL)
                   OR (t.lifecycle IN ('in_progress','awaiting_review') AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=t.id))
                 THEN 'This task cannot be ended in its current state.'
                 WHEN EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')
                 THEN CASE WHEN e.phase='held' THEN 'Confirm the restored work and release the database hold offline. Then retry End.'
                           ELSE 'Finish database recovery before ending tasks.' END END,
            EXISTS(SELECT 1 FROM accepted_branch)
         FROM tasks t JOIN projects p ON p.id=t.project_id LEFT JOIN task_ends e ON e.task_id=t.id
         WHERE t.id=?1"
        ))?.query_row([task], |r| {
            let stored = r.get::<_,Option<String>>(1)?;
            let unavailable = r.get::<_,Option<String>>(8)?;
            let phase = match stored.as_deref() {
                Some("ended") => EndPhase::Ended,
                Some("stopping") => EndPhase::Stopping,
                _ if unavailable.is_some() => EndPhase::Unavailable,
                Some("held") => EndPhase::Held,
                None => EndPhase::Available,
                _ => EndPhase::Unavailable,
            };
            let reason = match phase {
                EndPhase::Available if r.get::<_,bool>(9)? => "End releases the task's place. The accepted local result and task branch are kept.".into(),
                EndPhase::Available => "End stops work without accepting a result. Any workspace is kept.".into(),
                EndPhase::Unavailable => unavailable.unwrap_or_else(|| "Check task recovery before ending.".into()),
                _ => r.get(2)?,
            };
            Ok(TaskEndDto {
                task_id:task.into(), version:r.get(0)?, phase, reason, review_key:String::new(),
                choice:match r.get::<_,Option<String>>(3)?.as_deref() {
                    Some("keep") => Some(EndChoice::Keep),
                    Some("start_over") => Some(EndChoice::StartOver),
                    _ => None,
                },
                end_id:r.get(4)?, draft_id:r.get(5)?, attempt_id:r.get(6)?,
                workspace_count:r.get(7)?, original, dependents:Vec::new(),
            })
        })?;
    record.dependents = dependents(db, task)?;
    if record.phase != EndPhase::Ended
        && crate::workspace::cleanup::replacement_protected(db, task)?
    {
        record.phase = EndPhase::Unavailable;
        record.reason = "Review the linked replacement before ending this task.".into();
    }
    if record.phase == EndPhase::Available {
        let conflicts = resume_conflicts(db, task, false)?;
        let open = |c: &ResumeConflict| matches!(c.state, ResumeHold::Open(_));
        let reason = if conflicts
            .iter()
            .any(|c| matches!(c.state, ResumeHold::Unbound))
        {
            Some("Check the unmatched resume recovery record before ending.")
        } else if conflicts.iter().any(|c| open(c) && c.admitting) {
            Some("Use Cancel in recovery to retire this interrupted restart.")
        } else if conflicts.iter().any(open) {
            Some("Confirm process absence in recovery before ending this task.")
        } else if conflicts
            .iter()
            .any(|c| c.admitting && matches!(c.state, ResumeHold::Confirmed(_)))
        {
            Some("Use Cancel on the task to retire this interrupted restart.")
        } else {
            None
        };
        if let Some(reason) = reason {
            record.phase = EndPhase::Unavailable;
            record.reason = reason.into();
        }
    }
    if matches!(record.phase, EndPhase::Available | EndPhase::Held) {
        record.review_key = scope(db, task, &record.dependents)?;
    }
    if record.original {
        record
            .reason
            .push_str(" Edits in the Original folder stay in place.");
    }
    Ok(record)
}

pub(super) fn request(
    tx: &Transaction<'_>,
    command: &HumanCommand,
    now: &str,
) -> Result<OperationResult> {
    let op = command.operation_id();
    let (task, version, key, retry, selected) = match command {
        HumanCommand::EndTask {
            task_id,
            expected_version,
            review_key,
            choice,
            ..
        } => (task_id, *expected_version, review_key, None, Some(*choice)),
        HumanCommand::RetryEndTask {
            task_id,
            expected_version,
            review_key,
            end_id,
            ..
        } => (
            task_id,
            *expected_version,
            review_key,
            Some(end_id.as_str()),
            None,
        ),
        _ => bail!("Expected an End command"),
    };
    let current = projection(tx, task)?;
    let expected = if retry.is_some() {
        EndPhase::Held
    } else {
        EndPhase::Available
    };
    if current.phase == EndPhase::Unavailable {
        bail!("{}", current.reason)
    }
    if current.phase != expected
        || current.end_id.as_deref() != retry
        || current.version != version
        || key.is_empty()
        || *key != current.review_key
    {
        bail!(
            "The task, workspace, dependents or End status changed. Refresh and review End again."
        )
    }
    if selected == Some(EndChoice::StartOver) && current.original {
        bail!("Start over cannot copy an original folder task. Choose Keep workspace, then create a new draft with a separate workspace.")
    }
    let choice = selected
        .or(current.choice)
        .context("End choice is missing")?;
    let end_id = retry.unwrap_or(op);
    let next = version.checked_add(1).context("Task version exhausted")?;
    let reason = "Stopping work and checking task processes, output and workspace ownership.";
    if retry.is_some() {
        tx.execute(
            "UPDATE task_ends SET version=?2,phase='stopping',reason=?3,review_key=?4,
            stop_started_at=NULL,updated_at=?5 WHERE task_id=?1",
            params![task, next, reason, key, now],
        )?;
    }
    tx.execute(
        "UPDATE tasks SET lifecycle='ending',attention='pause_requested',ready_at=NULL,
        version=?2,updated_at=?3 WHERE id=?1",
        params![task, next, now],
    )?;
    if retry.is_none() {
        let name = match choice {
            EndChoice::Keep => "keep",
            EndChoice::StartOver => "start_over",
        };
        tx.execute("INSERT INTO task_ends(task_id,end_id,version,choice,phase,reason,scope_hash,review_key,updated_at)
            VALUES(?1,?2,?3,?4,'stopping',?5,'',?6,?7)",params![task,end_id,next,name,reason,key,now])?;
    }
    fence(tx, task, now)?;
    let hash = scope(tx, task, &current.dependents)?;
    tx.execute(
        "UPDATE task_ends SET scope_hash=?2 WHERE task_id=?1",
        params![task, hash],
    )?;
    let reviewed = json!({"end_id":end_id,"choice":choice,"attempt_id":current.attempt_id,
        "original":current.original,"workspace_count":current.workspace_count,"dependents":current.dependents});
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
        old_version,new_version,detail_json,created_at)
        VALUES(?1,?2,'human','task.end_requested','task',?3,?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            op,
            task,
            version,
            next,
            reviewed.to_string(),
            now
        ],
    )?;
    let mut receipt = super::result(op, "task", task.clone(), Some(next), "end_requested");
    receipt.detail = json!({"end_id":end_id,"choice":choice});
    Ok(receipt)
}

fn fence(tx: &Transaction<'_>, task: &str, now: &str) -> Result<()> {
    tx.execute("UPDATE task_access_grants SET state='revoked' WHERE task_id=?1 AND state IN ('queued','active')",
        [task])?;
    tx.execute(
        "UPDATE launch_permits SET state='released_nondelivery'
        WHERE state='issued' AND consumed_at IS NULL
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",
        [task],
    )?;
    tx.execute(
        "UPDATE trip_setup_permits SET state='revoked',consumed_at=?2
        WHERE purpose='runtime_probe' AND state='issued'
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",
        params![task, now],
    )?;
    tx.execute("UPDATE trip_runtime_probes SET state='failed',failure_reason='Task End requested',updated_at=?2
        WHERE admission_id IN (SELECT id FROM trip_runtime_admissions WHERE task_id=?1)
        AND (state='pending_approval' OR (state IN ('authorized','running','awaiting_resume','evidence_recorded')
            AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)))",params![task,now])?;
    tx.execute("UPDATE trip_runtime_admissions SET state='failed',failure_reason='Task End requested',updated_at=?2
        WHERE task_id=?1 AND state IN ('pending_approval','running','awaiting_publication')",params![task,now])?;
    tx.execute("UPDATE role_credentials SET revoked_at=?2 WHERE revoked_at IS NULL AND role_generation_id IN
        (SELECT g.id FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id WHERE e.task_id=?1)",
        params![task,now])?;
    tx.execute(
        "UPDATE single_agent_review_deliveries SET state='abandoned',
        reason='Task End requested before review launch',updated_at=?2 WHERE task_id=?1
        AND state IN ('reserved','ready')",
        params![task, now],
    )?;
    tx.execute("UPDATE guidance_messages SET state='cancelled',reason='Task End requested'
        WHERE state='queued' AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)", [task])?;
    let mut candidates = tx.prepare(
        "SELECT session_id,state,result_json FROM restart_candidates
        WHERE state NOT IN ('resumed','released_fresh_dispatch','cancelled','admitting')
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",
    )?;
    let pending = candidates
        .query_map([task], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (session, state, raw) in pending {
        let mut result = crate::domain::RestartCandidateResult::parse(&raw)?;
        result.validate_candidate_state(&state, &session)?;
        result.restart.terminalize_batch();
        tx.execute(
            "UPDATE restart_candidates SET state='cancelled',reason='Task End requested',
            updated_at=?2,result_json=?3 WHERE session_id=?1",
            params![session, now, result.encode()?],
        )?;
    }
    tx.execute(
        "UPDATE check_runs SET status='launch_failed',launch_state='proven_nondelivery',
        launch_error='Task ended before check launch',finished_at=?2 WHERE status='launch_reserved'
        AND launch_state='reserved' AND launch_boot_identity IS NULL AND recovery_root_pid IS NULL
        AND recovery_process_group_id IS NULL AND recovery_anchor_json IS NULL
        AND NOT EXISTS(SELECT 1 FROM check_processes WHERE check_id=check_runs.id)
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE controls SET state='cancelled',updated_at=?2
        WHERE state IN ('requested','proposed','draining','native_requested')
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",
        params![task, now],
    )?;
    tx.execute("UPDATE switch_intents SET state='cancelled',updated_at=?2
        WHERE state IN ('requested','ready_for_dispatch','validation_reserved','checkpoint_requested')
        AND attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)",params![task,now])?;
    let mut statement = tx.prepare(
        "SELECT s.id FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
        JOIN task_end_attempts e ON e.attempt_id=g.attempt_id WHERE e.task_id=?1",
    )?;
    let sessions = statement
        .query_map([task], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for session in sessions {
        crate::permissions::expire_session_in_transaction(tx, &session, "Task End requested")?;
        tx.execute("UPDATE input_leases SET revoked_at=?2,updated_at=?2 WHERE session_id=?1 AND revoked_at IS NULL",
            params![session,now])?;
        tx.execute(
            "UPDATE sessions SET desired_running=0 WHERE id=?1 AND desired_running!=0",
            [&session],
        )?;
        // Only the initial, still-unspent reservation has no earlier process to reconcile.
        tx.execute("UPDATE sessions SET status='launch_failed',launch_state='failed',updated_at=?2,
            exit_json=json_object('delivery','proven_nondelivery','reason','Ended before spawn')
            WHERE id=?1 AND status='launch_reserved' AND launch_state='reserved' AND resume_count=0
              AND process_identity_json IS NULL AND launch_boot_identity IS NULL AND recovery_root_pid IS NULL
              AND recovery_process_group_id IS NULL AND recovery_anchor_json IS NULL
              AND NOT EXISTS(SELECT 1 FROM session_processes WHERE session_id=?1)
              AND NOT EXISTS(SELECT 1 FROM resume_invocations WHERE session_id=?1)", params![session,now])?;
    }
    Ok(())
}

#[derive(PartialEq, serde::Serialize)]
struct Generation {
    kind: String,
    id: String,
    role_generation: Option<String>,
    epoch: Option<String>,
    process: Option<String>,
    root: Option<u32>,
    group: Option<i32>,
    anchor: Option<String>,
    boot: Option<String>,
    status: String,
    launch: String,
    exit: Option<String>,
    settled: bool,
    members: Vec<(u32, String, i32)>,
}

fn generations(db: &Connection, task: &str) -> Result<Vec<Generation>> {
    task_generations(db, task, false)
}

pub(crate) fn cleanup_evidence(db: &Connection, task: &str) -> Result<String> {
    review_evidence(db, task, None)
}

pub(crate) fn review_evidence(
    db: &Connection,
    task: &str,
    turn: Option<&crate::delivery::target::settlement::Turn>,
) -> Result<String> {
    let actors = task_generations(db, task, true)?;
    for actor in &actors {
        let recovered = turn.is_some_and(|t| {
            t.accounts_for(
                &actor.id,
                actor.role_generation.as_deref(),
                actor.epoch.as_deref(),
                actor.kind == "previous session",
            )
        });
        actor.check_exit(None, recovered)?;
    }
    json_hash(&actors)
}

fn task_generations(db: &Connection, task: &str, all: bool) -> Result<Vec<Generation>> {
    let mut query = db.prepare(
        "WITH owned AS (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1 AND NOT ?2
                        UNION SELECT id FROM attempts WHERE task_id=?1 AND ?2),
          actors AS (SELECT s.* FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
                     JOIN owned o ON o.attempt_id=g.attempt_id)
         SELECT 'session',id,transcript_epoch,process_identity_json,recovery_root_pid,recovery_process_group_id,
            recovery_anchor_json,launch_boot_identity,status,launch_state,exit_json,
            capture_state='complete' AND capture_error IS NULL,role_generation_id FROM actors
         UNION ALL SELECT 'previous session',i.session_id,i.prior_transcript_epoch,NULL,i.prior_recovery_root_pid,
            i.prior_recovery_process_group_id,i.prior_recovery_anchor_json,i.prior_launch_boot_identity,
            i.state,'previous',i.prior_exit_json,i.prior_transcript_epoch IS NOT NULL,s.role_generation_id
            FROM resume_invocations i JOIN actors s ON s.id=i.session_id
         UNION ALL SELECT 'check',id,NULL,NULL,recovery_root_pid,recovery_process_group_id,recovery_anchor_json,
            launch_boot_identity,status,launch_state,evidence_json,finished_at IS NOT NULL,NULL
            FROM check_runs WHERE attempt_id IN (SELECT attempt_id FROM owned)
         ORDER BY 1,2,3")?;
    let mut rows = query
        .query_map(params![task, all], |r| {
            Ok(Generation {
                kind: r.get(0)?,
                id: r.get(1)?,
                epoch: r.get(2)?,
                process: r.get(3)?,
                root: r.get(4)?,
                group: r.get(5)?,
                anchor: r.get(6)?,
                boot: r.get(7)?,
                status: r.get(8)?,
                launch: r.get(9)?,
                exit: r.get(10)?,
                settled: r.get(11)?,
                role_generation: r.get(12)?,
                members: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for actor in &mut rows {
        let sql = if actor.kind == "check" {
            "SELECT pid,native_start_marker,process_group_id FROM check_processes WHERE check_id=?1 ORDER BY 1,2,3"
        } else {
            "SELECT pid,native_start_marker,process_group_id FROM session_processes WHERE session_id=?1 ORDER BY 1,2,3"
        };
        actor.members = db
            .prepare_cached(sql)?
            .query_map([&actor.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(rows)
}

impl Generation {
    fn anchor(&self, boot: &str) -> Result<ProcessGenerationAnchor> {
        let anchor: ProcessGenerationAnchor = serde_json::from_str(
            self.anchor
                .as_deref()
                .context("Missing process generation")?,
        )?;
        if self.boot.as_deref() != Some(boot)
            || anchor.boot_identity != boot
            || Some(anchor.pid) != self.root
            || Some(anchor.process_group_id) != self.group
            || anchor.process_group_id <= 1
            || anchor.pid as i32 != anchor.process_group_id
            || anchor.native_start_marker.trim().is_empty()
        {
            bail!("The launch identity is incomplete or inconsistent")
        }
        Ok(anchor)
    }

    fn interrupt(&self, app: &Application, boot: &str) -> Result<()> {
        let anchor = self.anchor(boot)?;
        app.supervisor.interrupt_for_end(
            &self.id,
            self.role_generation
                .as_deref()
                .context("Missing role generation")?,
            self.epoch.as_deref().context("Missing invocation epoch")?,
            self.process
                .as_deref()
                .context("Missing invocation identity")?,
            &anchor,
        )
    }

    fn retain_members(
        &self,
        store: &Store,
        boot: &str,
        inventory: &[(u32, i32, String)],
    ) -> Result<()> {
        let (true, Some(epoch), Ok(leader)) = (
            self.kind == "session",
            self.epoch.as_deref(),
            self.anchor(boot),
        ) else {
            return Ok(());
        };
        crate::recovery::retain_group_members(
            store,
            &self.id,
            epoch,
            self.process.as_deref(),
            &leader,
            inventory,
        )?;
        Ok(())
    }

    fn verify(&self, boot: &str, inventory: &[(u32, i32, String)]) -> Result<()> {
        self.check_exit(Some((boot, inventory)), false)
    }

    fn check_exit(
        &self,
        live: Option<(&str, &[(u32, i32, String)])>,
        recovered: bool,
    ) -> Result<()> {
        let exit: Value = serde_json::from_str(self.exit.as_deref().unwrap_or("null"))?;
        if self.members.is_empty()
            && self.root.is_none()
            && self.group.is_none()
            && self.anchor.is_none()
            && self.process.is_none()
            && self.boot.is_none()
            && ((self.kind == "check"
                && self.launch == "proven_nondelivery"
                && self.settled
                && matches!(
                    self.status.as_str(),
                    "launch_failed" | "precondition_failed" | "retry_superseded"
                ))
                || (self.kind == "session"
                    && self.status == "launch_failed"
                    && self.launch == "failed"
                    && exit["delivery"] == "proven_nondelivery"))
        {
            return Ok(());
        }
        let recorded = self.boot.as_deref().context("Missing launch boot")?;
        let boot = live.map_or(recorded, |(boot, _)| boot);
        if live.is_some() && crate::supervisor::boot_identity_proves_reboot(recorded, boot) {
            if let Some(raw) = &self.anchor {
                let anchor: ProcessGenerationAnchor = serde_json::from_str(raw)?;
                if anchor.boot_identity != recorded {
                    bail!("Conflicting launch boot identities")
                }
            }
            return Ok(());
        }
        let anchor = self.anchor(boot)?;
        if self.members.is_empty()
            || self
                .members
                .iter()
                .any(|(pid, marker, _)| *pid == 0 || marker.trim().is_empty())
        {
            bail!("Missing process birth evidence")
        }
        if let Some((_, inventory)) = live {
            crate::recovery::verify_generation_absent_evidence(
                &self.kind,
                &self.id,
                &self.members,
                self.group,
                Some(&anchor),
                Some(recorded),
                boot,
                inventory,
            )?;
        }
        if recovered
            && (exit["capture_incomplete"] == true
                || exit["descendants_remained_after_kill"] == true
                || !exit["capture_write_error"].is_null()
                || !self.members.iter().any(|(pid, start, group)| {
                    *pid == anchor.pid
                        && *group == anchor.process_group_id
                        && crate::domain::same_process_start(start, &anchor.native_start_marker)
                }))
        {
            bail!("Check the interrupted reviewer's recorded process group.")
        }
        if !self.settled && !(recovered && self.kind == "session") {
            bail!("Output is not settled")
        }
        if self.kind == "check" {
            let observed = &exit["observed_stop"];
            if !matches!(self.status.as_str(), "finished" | "retry_superseded")
                || self.launch != "finished"
                || observed["check_id"] != self.id
                || observed["pid"] != anchor.pid
                || observed["native_start_marker"] != anchor.native_start_marker
                || observed["reaped"] != true
                || observed["members_quiet"] != true
                || exit["descendants_remained_after_kill"] != false
                || exit["capture_incomplete"] != false
                || !exit["capture_write_error"].is_null()
                || exit["process_group_id"] != anchor.process_group_id
                || exit["tracked_processes"].as_u64() != Some(self.members.len() as u64)
                || !self.members.iter().any(|(pid, start, group)| {
                    *pid == anchor.pid
                        && *group == anchor.process_group_id
                        && crate::domain::same_process_start(start, &anchor.native_start_marker)
                })
            {
                bail!("The check did not record a clean stop for this generation")
            }
            crate::recovery::require_capture_eof(&self.id, Some(recorded), &exit)?;
        } else {
            if exit["process_group_quiescent"] != true {
                bail!("Session exit did not establish quiescence")
            }
            if self.kind == "previous session" {
                if !matches!(self.status.as_str(), "exited" | "proven_nondelivery")
                    && !(recovered && self.status == "delivery_unknown")
                {
                    bail!("An earlier invocation has uncertain delivery")
                }
            } else {
                let identity: crate::domain::ProcessIdentity = serde_json::from_str(
                    self.process
                        .as_deref()
                        .context("Missing session identity")?,
                )?;
                if self.status != "exited"
                    || (self.launch != "finished" && !recovered)
                    || identity.process_group_id != anchor.process_group_id
                    || !self.members.iter().any(|(pid, start, group)| {
                        *pid == identity.pid
                            && (!recovered || *group == anchor.process_group_id)
                            && crate::domain::same_process_start(
                                start,
                                &identity.native_start_marker,
                            )
                    })
                {
                    bail!("Session exit does not match this invocation")
                }
            }
        }
        Ok(())
    }
}

// Visit every actor before reporting a failure so none loses this observation.
fn retain_members<'a>(
    store: &Store,
    actors: impl Iterator<Item = &'a Generation>,
    boot: &str,
    inventory: &[(u32, i32, String)],
) -> Result<()> {
    let mut outcome = Ok(());
    for actor in actors {
        outcome = outcome.and(actor.retain_members(store, boot, inventory));
    }
    outcome
}

#[cfg(test)]
pub(crate) fn retain_task_members_for_tests(
    store: &Store,
    task: &str,
    inventory: &[(u32, i32, String)],
) -> Result<()> {
    let actors = task_generations(&*store.lock()?, task, true)?;
    let boot = crate::supervisor::system_boot_identity()?;
    retain_members(store, actors.iter(), &boot, inventory)
}

// This snapshot is compared under the writer lock after process inspection.
// No signal or operating-system process query runs while that lock is held.
#[derive(PartialEq)]
struct Inventory {
    actors: Vec<Generation>,
    ownership: String,
    workspaces: Vec<EndFolder>,
}

#[derive(PartialEq)]
struct EndFolder {
    path: std::path::PathBuf,
    identity: String,
    state: String,
    failed_reservation: Option<String>,
}

impl Inventory {
    fn verify_folders(&self, artifacts: &std::path::Path) -> Result<()> {
        for folder in &self.workspaces {
            let path = &folder.path;
            let missing =
                matches!(path.symlink_metadata(), Err(e) if e.kind()==std::io::ErrorKind::NotFound);
            if let Some(attempt) = &folder.failed_reservation {
                // Only an untouched destination of this scheduler's failed reservation can be abandoned.
                let worktrees = artifacts.join("worktrees");
                let parent = match worktrees.symlink_metadata() {
                    Ok(meta) if meta.is_dir() => worktrees.as_path(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => artifacts,
                    _ => bail!("The workspace location is uncertain. Check the worktrees folder before retrying End."),
                };
                if !missing
                    || !uuid::Uuid::parse_str(attempt).is_ok_and(|id| id.to_string() == *attempt)
                    || path != &worktrees.join(attempt)
                    || !parent
                        .canonicalize()
                        .is_ok_and(|resolved| resolved == parent)
                {
                    bail!("The reserved workspace may already contain files or its location changed. Check workspace recovery before retrying End.")
                }
                continue;
            }
            if missing && matches!(folder.state.as_str(), "reserved" | "recovery_required") {
                continue;
            }
            if !crate::workspace::inspect_for_registration(path)
                .is_ok_and(|repo| repo.identity == folder.identity && repo.root == *path)
            {
                bail!("A workspace is missing or its repository changed. Verify its location and retry End.")
            }
        }
        Ok(())
    }
}

fn inventory(db: &Connection, task: &str) -> Result<Inventory> {
    let ownership: String = db.query_row(
        "WITH owned AS (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
         SELECT json_array(
          (SELECT json_group_array(json_array(a.id,a.task_id,a.status,a.phase,a.configuration_revision,
             w.id,w.state,w.path,w.repository_identity,w.worktree_head,typeof(w.policy_json),
             CASE WHEN w.state='recovery_required' THEN hex(w.policy_json) ELSE w.policy_json END) ORDER BY a.id)
           FROM attempts a LEFT JOIN workspaces w ON w.attempt_id=a.id JOIN owned o ON o.attempt_id=a.id),
          (SELECT json_group_array(json_array(id,task_id,attempt_id,repository_identity,state,
             process_identity_json,separate_workspace) ORDER BY id) FROM claims
           WHERE task_id=?1 OR attempt_id IN owned),
          (SELECT json_group_array(json_array(g.id,g.attempt_id,g.generation,g.authority_generation,
             g.status,g.config_revision,g.lane_id,s.id,s.resume_count,s.desired_running) ORDER BY g.id,s.id)
           FROM role_generations g LEFT JOIN sessions s ON s.role_generation_id=g.id WHERE g.attempt_id IN owned),
          (SELECT json_group_array(json_array(id,attempt_id,state,role,settings_revision,consumed_at,
             switch_intent_id,lane_id,consumed_generation_id) ORDER BY id) FROM launch_permits WHERE attempt_id IN owned),
          (SELECT json_group_array(json_array(id,attempt_id,session_id,process_identity_json,detail_json) ORDER BY id)
             FROM recovery_records WHERE state='attention_required' AND attempt_id IN owned),
          (SELECT json_group_array(json_array(id,attempt_id,kind,state,payload_json) ORDER BY id)
             FROM controls WHERE attempt_id IN owned),
          (SELECT json_group_array(json_array(id,attempt_id,state,old_generation_id,new_generation_id) ORDER BY id)
             FROM switch_intents WHERE attempt_id IN owned),
          (SELECT json_group_array(json_array(id,parent_attempt_id,new_attempt_id,snapshot_id,state,result_json,updated_at)
             ORDER BY id) FROM rework_intents WHERE parent_attempt_id IN owned OR new_attempt_id IN owned),
          (SELECT json_group_array(json_array(id,attempt_id,candidate_hash,check_id,finished_at) ORDER BY id)
             FROM check_runs WHERE attempt_id IN owned))", [task], |r| r.get(0))?;
    let mut folders = db.prepare(
        "SELECT w.path,w.repository_identity,w.state,
            CASE WHEN w.state='recovery_required' AND EXISTS(
                SELECT 1 FROM claims c WHERE c.attempt_id=w.attempt_id AND c.state='unknown')
              THEN w.attempt_id END
        FROM workspaces w
        JOIN task_end_attempts e ON e.attempt_id=w.attempt_id
        WHERE e.task_id=?1 AND (EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=w.attempt_id
            AND c.state IN ('reserved','launching','running','unknown','stopping'))
          OR EXISTS(SELECT 1 FROM rework_intents i WHERE i.new_attempt_id=w.attempt_id
            AND i.state IN ('materializing','recovery_required')))
        UNION SELECT p.repository_path,p.repository_identity,'project',NULL FROM projects p
          JOIN tasks t ON t.project_id=p.id JOIN attempts a ON a.task_id=t.id
          JOIN workspaces w ON w.attempt_id=a.id WHERE t.id=?1 AND w.state='recovery_required'
        ORDER BY 1,2,3,4",
    )?;
    let workspaces = folders
        .query_map([task], |r| {
            Ok(EndFolder {
                path: r.get::<_, String>(0)?.into(),
                identity: r.get(1)?,
                state: r.get(2)?,
                failed_reservation: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Inventory {
        actors: generations(db, task)?,
        ownership,
        workspaces,
    })
}

fn ownership_hold(db: &Connection, task: &str) -> Result<Option<String>> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_setup_runs s
        JOIN workspaces w ON w.id=s.workspace_id JOIN attempts a ON a.id=w.attempt_id
        WHERE a.task_id=?1 AND s.state='preparing')",
        [task],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(Some(
            "Wait for workspace setup to exit before ending this task.".into(),
        ));
    }
    // A reserved resume can fail after the fence. Its exact record must stay
    // open to own unknown claims until the normal verified End settlement.
    let mut owned_refusals = Vec::new();
    for conflict in resume_conflicts(db, task, true)? {
        match conflict.state {
            ResumeHold::Open(id) => owned_refusals.push(id),
            ResumeHold::Unbound => {
                return Ok(Some(
                    "A resume recovery record has no verified owner.".into(),
                ))
            }
            _ => {}
        }
    }
    Ok(db.query_row(
        "WITH owned AS (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1),
          roles AS (SELECT * FROM role_generations WHERE attempt_id IN owned),
          actors AS (SELECT * FROM sessions WHERE role_generation_id IN (SELECT id FROM roles)),
          restored AS (
            SELECT r.attempt_id,r.session_id,r.detail_json,r.process_identity_json,
                   json_extract(r.detail_json,'$.kind') AS kind
            FROM recovery_records r
            JOIN recovery_records h ON h.id='database-restore-hold'
              AND json_extract(h.detail_json,'$.operation_id')=json_extract(r.detail_json,'$.operation_id')
            JOIN task_ends e ON e.task_id=?1 AND e.end_id=json_extract(r.detail_json,'$.held_end_id')
            JOIN attempts a ON a.id=r.attempt_id AND a.status='held'
            WHERE r.attempt_id IN owned AND r.state='resolved_quiescent'
          ),
          failed_workspace AS (
            SELECT c.id,c.attempt_id,r.id AS recovery_id FROM claims c
            JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
            JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
            JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
            JOIN recovery_records r ON r.attempt_id=a.id AND r.state='attention_required'
            WHERE t.id=?1 AND a.status='needs_recovery' AND c.state='unknown' AND w.state='recovery_required'
              AND c.process_identity_json IS NULL AND r.process_identity_json IS NULL AND r.session_id IS NULL
              AND json_extract(r.detail_json,'$.kind')='workspace_reservation'
              AND json_extract(r.detail_json,'$.workspace_id')=w.id AND json_extract(r.detail_json,'$.claim_id')=c.id
              AND json_extract(r.detail_json,'$.attempt_id')=a.id AND json_extract(r.detail_json,'$.task_id')=t.id
              AND json_extract(r.detail_json,'$.base_revision')=a.base_revision
              AND json_extract(r.detail_json,'$.repository_identity')=p.repository_identity
              AND json_extract(r.detail_json,'$.repository_path')=p.repository_path
              AND json_extract(r.detail_json,'$.worktree_path')=w.path
              AND json_extract(r.detail_json,'$.observed_filesystem.stage') IN
                    ('repository_inspection','repository_identity','repository_base_revision')
              AND json_type(r.detail_json,'$.observed_filesystem.worktree_path_exists')='false'
              AND json_extract(r.detail_json,'$.observed_filesystem.worktree_path')=w.path
              AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_mode')='isolated_worktree'
              AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_ownership')='owned_worktree'
              AND w.worktree_head=w.base_revision
              AND EXISTS(SELECT 1 FROM audit_events h WHERE h.entity_kind='attempt'
                  AND h.entity_id=a.id AND h.event_code='workspace.dispatch_intent')
              AND NOT EXISTS(SELECT 1 FROM audit_events h WHERE h.entity_kind='workspace'
                  AND h.entity_id=w.id AND h.event_code='workspace.recovery.reserved')
              AND NOT EXISTS(SELECT 1 FROM snapshots WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM rework_intents i WHERE i.new_attempt_id=a.id OR i.parent_attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM claims other WHERE other.attempt_id=a.id AND other.id!=c.id)
              AND NOT EXISTS(SELECT 1 FROM roles WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id AND state!='released_nondelivery')
          ),
          failed_rework AS (
            SELECT i.id,a.id AS attempt_id FROM rework_intents i
            JOIN attempts a ON a.id=i.new_attempt_id AND a.parent_attempt_id=i.parent_attempt_id
            JOIN attempts parent ON parent.id=i.parent_attempt_id AND parent.task_id=a.task_id
            JOIN snapshots s ON s.id=i.snapshot_id AND s.attempt_id=parent.id AND s.complete=1
            JOIN claims c ON c.attempt_id=parent.id AND c.task_id=a.task_id AND c.state='running'
            JOIN workspaces prior ON prior.attempt_id=parent.id AND prior.state='ready'
              AND prior.repository_identity=c.repository_identity
            JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=c.repository_identity
            WHERE a.task_id=?1 AND parent.status='rework_staging' AND w.state IN ('reserved','recovery_required')
              AND json_valid(w.policy_json)
              AND ((w.base_revision=s.snapshot_base
                    AND NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id IN (parent.id,a.id))
                    AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=parent.id)
                    AND (NOT EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=a.task_id
                        AND reserved_base IS NOT NULL)
                      OR (json_extract(w.policy_json,'$.workspace_mode')='main_checkout'
                        AND json_extract(w.policy_json,'$.workspace_ownership')='borrowed_checkout'
                        AND w.path=prior.path AND c.separate_workspace IS NULL)))
                OR (w.base_revision=a.base_revision AND prior.base_revision=a.base_revision
                    AND parent.base_revision=a.base_revision AND s.original_base=a.base_revision
                    AND s.workspace_id=prior.id AND s.workspace_hash=s.manifest_hash
                    AND s.candidate_head=w.worktree_head AND w.worktree_head=s.snapshot_base
                    AND (s.kind='candidate' OR (s.kind='accepted' AND parent.accepted_snapshot_id=s.id
                         AND parent.candidate_hash=s.manifest_hash))
                    AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
                    AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
                    AND w.path!=prior.path
                    AND EXISTS(SELECT 1 FROM task_workspace_plans plan
                        JOIN tasks t ON t.id=plan.task_id JOIN projects p ON p.id=t.project_id
                        JOIN task_branch_owners owner ON owner.task_id=plan.task_id AND owner.attempt_id=parent.id
                        JOIN task_branch_owners child ON child.parent=owner.attempt_id AND child.task_id=owner.task_id
                        JOIN sealed_local_candidates sealed ON sealed.attempt_id=owner.attempt_id
                        WHERE plan.task_id=a.task_id AND plan.reserved_base=a.base_revision
                          AND w.path!=p.repository_path AND c.repository_identity=p.repository_identity
                          AND owner.state='owned' AND owner.workspace_id=prior.id AND owner.head=w.worktree_head
                          AND child.attempt_id=a.id AND child.workspace_id=w.id AND child.state='reserved'
                          AND child.head=owner.head AND child.branch=owner.branch
                          AND sealed.candidate_hash=s.manifest_hash
                          AND (s.kind='accepted' OR sealed.snapshot_id=s.id))))
              AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.lineage_snapshot_id')=s.id
              AND ((i.state='recovery_required' AND a.status='needs_recovery')
                OR (i.state='materializing' AND a.status='materialization_pending'))
              AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM claims other JOIN workspaces sibling ON sibling.attempt_id=other.attempt_id
                WHERE other.id!=c.id AND sibling.path=w.path
                  AND other.state IN ('reserved','launching','running','unknown','stopping'))
              AND NOT EXISTS(SELECT 1 FROM roles WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id)
          ),
          prelaunch AS (
            SELECT id,attempt_id FROM failed_workspace
            UNION ALL
            SELECT c.id,c.attempt_id FROM restored r JOIN claims c ON c.attempt_id=r.attempt_id
            WHERE r.kind='database_restore_claim' AND c.state='unknown'
              AND c.process_identity_json IS NULL AND r.process_identity_json IS NULL
              AND json_extract(r.detail_json,'$.verification.attempt_id')=c.attempt_id
              AND json_extract(r.detail_json,'$.prior_state')='reserved'
              AND json_extract(r.detail_json,'$.claim_id')=c.id
              AND EXISTS(SELECT 1 FROM json_each(r.detail_json,'$.verification.claims') v
                WHERE json_extract(v.value,'$.claim_id')=c.id
                  AND json_extract(v.value,'$.source')='restore_recorded_prelaunch_reservation')
              AND NOT EXISTS(SELECT 1 FROM roles WHERE attempt_id=c.attempt_id)
              AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=c.attempt_id)
              AND NOT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=c.attempt_id AND state!='reserved')
          )
         SELECT CASE
          WHEN EXISTS(SELECT 1 FROM trip_runtime_admissions r JOIN trip_runtime_probes p ON p.admission_id=r.id
            WHERE r.task_id=?1 AND (p.state IN ('authorized','running','awaiting_resume','evidence_recorded')
              OR (p.attempt_id IS NOT NULL AND p.attempt_id NOT IN owned)
              OR (p.session_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM actors s JOIN roles g ON g.id=s.role_generation_id
                WHERE s.id=p.session_id AND g.attempt_id=p.attempt_id AND g.role=p.role))))
            THEN 'The task preparation identity is uncertain. Review Project setup before retrying End.'
          WHEN EXISTS(SELECT 1 FROM claims c JOIN attempts a ON a.id=c.attempt_id
            LEFT JOIN workspaces w ON w.attempt_id=a.id
            WHERE (c.task_id=?1 OR c.attempt_id IN owned) AND
              (c.task_id!=a.task_id OR c.attempt_id NOT IN owned
               OR (w.id IS NULL AND (c.separate_workspace IS NOT NULL OR c.id NOT IN (SELECT id FROM prelaunch)))
               OR w.repository_identity!=c.repository_identity OR w.base_revision!=a.base_revision
               OR (c.state IN ('reserved','running','unknown','stopping') AND EXISTS(
                   SELECT 1 FROM claims other JOIN workspaces sibling ON sibling.attempt_id=other.attempt_id
                   WHERE other.id!=c.id AND sibling.path=w.path
                     AND other.state IN ('reserved','launching','running','unknown','stopping')))
               OR (c.separate_workspace IS NOT NULL AND c.separate_workspace!=w.id)
               OR c.state='launching'
               OR (c.state='reserved' AND (w.state!='reserved' OR a.status!='workspace_reserved'
                   OR c.process_identity_json IS NOT NULL OR EXISTS(SELECT 1 FROM roles g WHERE g.attempt_id=a.id)
                   OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id)))
               OR (c.state IN ('running','unknown','stopping') AND w.state!='ready'
                   AND c.id NOT IN (SELECT id FROM prelaunch))
               OR (c.state IN ('unknown','stopping') AND c.id NOT IN (SELECT id FROM prelaunch)
                 AND NOT EXISTS(
                   SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id AND r.state='attention_required'
                    AND (r.session_id IS NOT NULL OR json_extract(r.detail_json,'$.check_id') IS NOT NULL))
                 AND NOT EXISTS(
                   SELECT 1 FROM restored r WHERE r.attempt_id=a.id AND c.state='unknown' AND (
                     (r.kind='database_restore_session' AND json_extract(r.detail_json,'$.verification.session_id')=r.session_id
                       AND EXISTS(SELECT 1 FROM actors s JOIN roles g ON g.id=s.role_generation_id
                         WHERE s.id=r.session_id AND g.attempt_id=a.id AND s.process_identity_json IS r.process_identity_json))
                     OR (r.kind='database_restore_check' AND json_extract(r.detail_json,'$.verification.attempt_id')=a.id
                       AND EXISTS(SELECT 1 FROM check_runs k JOIN json_each(r.detail_json,'$.verification.checks') v
                         ON k.id=json_extract(v.value,'$.check_id')
                         WHERE k.id=json_extract(r.detail_json,'$.check_id') AND k.attempt_id=a.id)))))
               OR c.state NOT IN ('reserved','running','complete','failed','cancelled','unknown','stopping')
               OR (c.process_identity_json IS NOT NULL AND NOT EXISTS(SELECT 1 FROM actors s JOIN roles g
                    ON g.id=s.role_generation_id WHERE g.attempt_id=a.id AND s.process_identity_json=c.process_identity_json))))
            OR EXISTS(SELECT 1 FROM attempts a LEFT JOIN workspaces w ON w.attempt_id=a.id
               WHERE a.task_id=?1 AND a.id NOT IN (SELECT attempt_id FROM prelaunch)
                 AND a.id NOT IN (SELECT attempt_id FROM failed_rework)
                 AND (w.state IN ('unknown','materializing','recovery_required')
                 OR (w.state='reserved' AND NOT EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id AND c.state='reserved'))
                 OR (a.status IN ('workspace_reserved','running','held','needs_input','needs_recovery','restart_parked')
                   AND (w.id IS NULL OR NOT EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id)))
                 OR (NOT EXISTS(SELECT 1 FROM roles g WHERE g.attempt_id=a.id)
                   AND NOT EXISTS(SELECT 1 FROM rework_intents ri WHERE ri.new_attempt_id=a.id
                      AND ri.parent_attempt_id=a.parent_attempt_id AND ri.state IN ('paused','reserved','cancelled','completed'))
                   AND NOT EXISTS(SELECT 1 FROM audit_events h WHERE h.entity_kind='attempt'
                       AND h.entity_id=a.id AND h.event_code='workspace.dispatch_intent'))))
            THEN 'Workspace ownership is uncertain. Check the recorded reservation and repository locations before retrying End.'
          WHEN EXISTS(SELECT 1 FROM roles g WHERE NOT EXISTS(SELECT 1 FROM actors s WHERE s.role_generation_id=g.id))
            OR EXISTS(SELECT 1 FROM actors s WHERE s.desired_running!=0 OR s.resume_count>
                (SELECT count(*) FROM resume_invocations i WHERE i.session_id=s.id))
            OR EXISTS(SELECT 1 FROM launch_permits p WHERE p.attempt_id IN owned AND NOT
                ((p.state='released_nondelivery' AND p.consumed_at IS NULL AND p.consumed_generation_id IS NULL) OR
                 (p.state='consumed' AND p.consumed_at IS NOT NULL AND EXISTS(SELECT 1 FROM roles g
                    WHERE g.id=p.consumed_generation_id AND g.attempt_id=p.attempt_id
                      AND g.role=p.role AND g.config_revision=p.settings_revision
                      AND g.lane_id=p.lane_id))))
            OR EXISTS(SELECT 1 FROM trip_setup_permits WHERE attempt_id IN owned AND state='issued')
            OR EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id IN owned
                AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
            OR EXISTS(SELECT 1 FROM workflow_execution_boundary_conflicts x
                JOIN workflow_execution_boundaries b ON b.id=x.boundary_id
                WHERE b.role_generation_id IN (SELECT id FROM roles))
            OR EXISTS(SELECT 1 FROM role_credentials WHERE role_generation_id IN (SELECT id FROM roles) AND revoked_at IS NULL)
            OR EXISTS(SELECT 1 FROM input_leases WHERE session_id IN (SELECT id FROM actors) AND revoked_at IS NULL)
            THEN 'A launch, role or input owner is unaccounted for. Reconcile the invocation before retrying End.'
          WHEN EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=?1 AND state IN ('opening','open','unknown'))
            OR EXISTS(SELECT 1 FROM cmux_session_surfaces WHERE (session_id IN (SELECT id FROM actors)
                OR task_workspace_id IN (SELECT id FROM cmux_task_workspaces WHERE task_id=?1))
               AND (surface_state IN ('opening','open','unknown') OR attachment_state IN ('pending','live')))
            OR EXISTS(SELECT 1 FROM cmux_attachment_routes WHERE session_id IN (SELECT id FROM actors)
               AND (surface_state IN ('opening','open','unknown') OR attachment_state IN ('pending','live')))
            THEN 'Close the task’s cmux terminals and verify their attachments before retrying End.'
          WHEN EXISTS(SELECT 1 FROM permission_requests pr WHERE (attempt_id IN owned OR task_id=?1)
                AND (state='pending' OR delivery_state IN ('reserved','unknown')
                  OR (consumed_at IS NULL AND delivery_state='delivered' AND reserved_behavior='allow'
                   AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions n WHERE n.permission_request_id=pr.id))))
            OR EXISTS(SELECT 1 FROM guidance_messages WHERE attempt_id IN owned
                AND state IN ('queued','delivery_reserved','written_awaiting_submit','delivery_unknown'))
            OR EXISTS(SELECT 1 FROM review_requests r WHERE attempt_id IN owned
                AND (delivery_state IN ('launching','ambiguous') OR (delivery_state='delivered'
                      AND NOT EXISTS(SELECT 1 FROM actors s WHERE s.id=r.session_id AND s.role_generation_id=r.role_generation_id))))
            OR EXISTS(SELECT 1 FROM single_agent_review_deliveries d WHERE d.attempt_id IN owned AND
                (d.state='materializing' OR (d.state IN ('launched','finished') AND NOT EXISTS(
                    SELECT 1 FROM actors s WHERE s.id=d.session_id AND s.role_generation_id=d.role_generation_id))))
            OR EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id IN owned AND state IN ('reserved','capturing','recovery_required'))
            OR EXISTS(SELECT 1 FROM rework_intents WHERE (new_attempt_id IN owned OR parent_attempt_id IN owned)
                AND state IN ('materializing','recovery_required') AND id NOT IN (SELECT id FROM failed_rework))
            OR EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity IS NULL OR
                repository_identity=(SELECT p.repository_identity FROM tasks t JOIN projects p ON p.id=t.project_id WHERE t.id=?1))
            THEN 'A permission, message, review or workspace operation is unsettled. Check delivery and recovery before retrying End.'
          WHEN EXISTS(SELECT 1 FROM recovery_records r WHERE r.state='attention_required'
             AND r.id NOT IN (SELECT recovery_id FROM failed_workspace)
             AND r.id NOT IN (SELECT value FROM json_each(?2))
             AND (r.attempt_id IN owned OR r.session_id IN (SELECT id FROM actors)
               OR json_extract(r.detail_json,'$.check_id') IN (SELECT id FROM check_runs WHERE attempt_id IN owned))
             AND NOT (r.attempt_id IS NOT NULL AND r.attempt_id IN owned AND (
               (r.session_id IS NOT NULL AND EXISTS(SELECT 1 FROM actors s JOIN roles g ON g.id=s.role_generation_id
                  WHERE s.id=r.session_id AND g.attempt_id=r.attempt_id
                     AND coalesce(json_extract(r.detail_json,'$.role_generation_id'),g.id)=g.id
                     AND coalesce(json_extract(r.detail_json,'$.transcript_epoch'),s.transcript_epoch)=s.transcript_epoch
                     AND (r.process_identity_json IS NULL OR r.process_identity_json=s.process_identity_json)))
               OR EXISTS(SELECT 1 FROM check_runs c WHERE c.id=json_extract(r.detail_json,'$.check_id')
                  AND c.attempt_id=r.attempt_id)
               OR (r.session_id IS NULL AND r.process_identity_json IS NULL
                   AND coalesce(json_extract(r.detail_json,'$.kind')='coordinator_failure',0)))))
            THEN 'A recovery record has no verified owner. Reconcile it before retrying End.'
         END", params![task, serde_json::to_string(&owned_refusals)?], |r| r.get(0))?)
}

#[derive(PartialEq)]
pub(crate) struct RestoredEnds(Vec<(String, String, i64, Inventory)>);

pub(crate) fn restore_inventory(db: &Connection) -> Result<RestoredEnds> {
    let mut statement = db.prepare(
        "SELECT e.task_id,e.end_id,e.version,
            e.phase='held' AND t.lifecycle='ending' AND t.version=e.version
         FROM task_ends e JOIN tasks t ON t.id=e.task_id WHERE e.phase!='ended' ORDER BY e.task_id",
    )?;
    let mut rows = statement.query([])?;
    let mut ends = Vec::new();
    while let Some(row) = rows.next()? {
        let task: String = row.get(0)?;
        if !row.get::<_, bool>(3)? {
            bail!("Restored End for task {task} is not held at its recorded version.")
        }
        if let Some(reason) = ownership_hold(db, &task)? {
            bail!("Cannot release the restore hold for task {task}. {reason}")
        }
        let snapshot = inventory(db, &task)?;
        ends.push((task, row.get(1)?, row.get(2)?, snapshot));
    }
    Ok(RestoredEnds(ends))
}

impl RestoredEnds {
    pub(crate) fn verify(&self, store: &Store) -> Result<()> {
        if self.0.iter().all(|(_, _, _, item)| item.actors.is_empty()) {
            return Ok(());
        }
        let boot = crate::supervisor::system_boot_identity()?;
        let processes = crate::recovery::process_inventory()?;
        let actors = self.0.iter().flat_map(|(_, _, _, item)| &item.actors);
        retain_members(store, actors, &boot, &processes)?;
        for (task, _, _, item) in &self.0 {
            for actor in &item.actors {
                actor.verify(&boot, &processes).with_context(|| format!(
                    "Task {task} has an unverified {} {}. Check stopped processes and output before releasing the restore hold. Lost evidence may require a computer restart.",
                    actor.kind, actor.id
                ))?;
            }
        }
        Ok(())
    }
}

enum Stop {
    Quiet,
    Waiting,
    Held(String),
}

fn observe(app: &Application, actors: &[Generation], first: bool) -> Result<Stop> {
    if actors.is_empty() {
        return Ok(Stop::Quiet);
    }
    let boot = crate::supervisor::system_boot_identity()?;
    let attached = app.supervisor.attached_session_ids()?;
    let mut waiting = false;
    let mut uncertain = false;
    for actor in actors {
        if actor.kind == "session" && attached.contains(&actor.id) {
            if first && actor.status == "running" && actor.interrupt(app, &boot).is_err() {
                uncertain = true;
            }
            waiting = true;
        } else if actor.kind == "check"
            && actor.status == "running"
            && actor.boot.as_deref() == Some(boot.as_str())
        {
            // The check worker owns the child and its output pipes. It observes the End fence.
            waiting = true;
        }
    }
    if uncertain {
        return Ok(Stop::Held("A session identity or interrupt could not be verified. Check running sessions before retrying End.".into()));
    }
    if waiting {
        return Ok(Stop::Waiting);
    }
    let processes = crate::recovery::process_inventory()?;
    retain_members(&app.store, actors.iter(), &boot, &processes)?;
    for actor in actors {
        if actor.verify(&boot, &processes).is_err() {
            let reason = if actor.kind == "check" {
                "A check’s process or output closure is unverified. Wait for output to close and retry End. If evidence was lost, restart the computer first."
            } else {
                "A session or child process has not been verified stopped. Check running sessions and recovery, then retry End. Lost process evidence may require a computer restart."
            };
            return Ok(Stop::Held(reason.into()));
        }
    }
    Ok(Stop::Quiet)
}

struct PendingEnd {
    task: String,
    end_id: String,
    version: i64,
    hash: String,
    started: Option<String>,
}

pub(crate) fn advance_one(app: &Application) -> Result<Option<Value>> {
    let pending = app
        .store
        .lock()?
        .query_row(
            "SELECT task_id,end_id,version,scope_hash,stop_started_at FROM task_ends
         WHERE phase='stopping' ORDER BY updated_at,task_id LIMIT 1",
            [],
            |r| {
                Ok(PendingEnd {
                    task: r.get(0)?,
                    end_id: r.get(1)?,
                    version: r.get(2)?,
                    hash: r.get(3)?,
                    started: r.get(4)?,
                })
            },
        )
        .optional()?;
    let Some(pending) = pending else {
        return Ok(None);
    };
    match advance(app, &pending) {
        Ok(action) => Ok(action),
        Err(error) => {
            // Never repeat a partially observed stop as fresh authority on the next tick.
            let held = app.store.lock()?.execute("UPDATE task_ends SET phase='held',updated_at=?4,
                reason='End could not verify or save the final state. Check service status and task recovery before retrying.'
                WHERE task_id=?1 AND end_id=?2 AND version=?3 AND phase='stopping'",
                params![pending.task,pending.end_id,pending.version,Utc::now().to_rfc3339()])?;
            if held == 0 {
                return Ok(None);
            }
            Err(error.context("Task End is held until an explicit retry"))
        }
    }
}

fn advance(app: &Application, pending: &PendingEnd) -> Result<Option<Value>> {
    let PendingEnd {
        task,
        end_id,
        version,
        hash,
        started,
    } = pending;
    let task = task.as_str();
    let now = Utc::now();
    let time = now.to_rfc3339();
    let has_actors: bool = app.store.lock()?.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
         WHERE e.task_id=?1)", [task], |r| r.get(0))?;
    let observed = !has_actors
        || matches!(
            app.supervisor.reconcile_inventory(),
            Ok(crate::supervisor::ProcessInventory::Observed)
        );
    let before = {
        let mut db = app.store.lock()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute("UPDATE task_ends SET stop_started_at=coalesce(stop_started_at,?4),updated_at=?4
            WHERE task_id=?1 AND end_id=?2 AND version=?3 AND phase='stopping' AND stop_started_at IS ?5",
            params![task,end_id,version,time,started])?;
        if changed != 1 {
            return Ok(None);
        }
        let before = if observed && scope(&tx, task, &dependents(&tx, task)?)? == *hash {
            Some(inventory(&tx, task)?)
        } else {
            None
        };
        tx.commit()?;
        before
    };
    let mut stop = match &before {
        Some(snapshot) => observe(app,&snapshot.actors,started.is_none()).unwrap_or_else(|_| Stop::Held(
            "The process identity or stop request could not be verified. Review running sessions and retry End.".into())),
        None if !observed => Stop::Held("Process information is unavailable. Check service status and retry End.".into()),
        None => Stop::Held("The task, folder or dependents changed. Review the updated scope and retry End.".into()),
    };
    if matches!(stop, Stop::Waiting) {
        if started
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()?
            .is_none_or(|at| {
                now.signed_duration_since(at).num_seconds()
                    < crate::supervisor::GRACEFUL_STOP_SECONDS
            })
        {
            return Ok(None);
        }
        stop = Stop::Held(
            "Work is still attached. Review stop recovery for each remaining agent or check, then retry End."
                .into(),
        );
    }
    // Acquire in the same order as scheduled stop. Do not wait behind a materializer.
    let needs_guards =
        matches!(stop, Stop::Quiet) && before.as_ref().is_some_and(|i| !i.workspaces.is_empty());
    let _guards = if needs_guards {
        match (
            app.store.try_root_preparation_guard(),
            app.rework_lock.try_lock(),
        ) {
            (Ok(root), Ok(rework)) => Some((root, rework)),
            _ => {
                stop = Stop::Held(
                    "Workspace preparation is busy. Wait for it to finish and retry End.".into(),
                );
                None
            }
        }
    } else {
        None
    };
    if let (Stop::Quiet, Some(snapshot)) = (&stop, &before) {
        if let Err(error) = snapshot.verify_folders(&app.paths.artifacts) {
            stop = Stop::Held(error.to_string());
        } else {
            let db = app.store.lock()?;
            if let Err(error) = crate::delivery::round::check_end(&db, task)
                .and_then(|()| crate::workspace::branch::verify_transfers_for_end(&db, task))
            {
                stop = Stop::Held(error.to_string());
            }
        }
    }
    let mut db = app.store.lock()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let valid: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM task_ends e JOIN tasks t ON t.id=e.task_id
        WHERE e.task_id=?1 AND e.end_id=?2 AND e.version=?3 AND t.version=e.version AND e.phase='stopping'
        AND e.scope_hash=?4 AND t.lifecycle='ending')",params![task,end_id,version,hash], |r|r.get(0))?;
    if !valid {
        return Ok(None);
    }
    let review = projection(&tx, task)?;
    if matches!(stop, Stop::Quiet) {
        if scope(&tx, task, &review.dependents)? != *hash || Some(inventory(&tx, task)?) != before {
            stop = Stop::Held(
                "The task or its process evidence changed. Review it and retry End.".into(),
            );
        } else {
            crate::delivery::round::end_capture(&tx, task, &time)?;
            if let Some(reason) = ownership_hold(&tx, task)? {
                stop = Stop::Held(reason);
            }
        }
    }
    let (action, draft) = if let Stop::Held(reason) = stop {
        tx.execute(
            "UPDATE task_ends SET phase='held',reason=?2,updated_at=?3 WHERE task_id=?1",
            params![task, reason, time],
        )?;
        ("task.end_held", None)
    } else {
        let draft = finish(&tx, &review, &time)?;
        ("task.ended", draft)
    };
    let detail = json!({"end_id":end_id,"choice":review.choice,"task_id":task,"draft_id":draft,
        "attempt_id":review.attempt_id,"workspace_count":review.workspace_count,"original":review.original,
        "dependents":review.dependents});
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
        new_version,detail_json,created_at) VALUES(?1,?2,'service',?3,'task',?4,?5,?6,?7)",
        params![
            uuid::Uuid::new_v4().to_string(),
            end_id,
            action,
            task,
            version,
            detail.to_string(),
            time
        ],
    )?;
    tx.commit()?;
    Ok(Some(
        json!({"action":action,"task_id":task,"end_id":end_id,"draft_id":draft}),
    ))
}

fn finish(tx: &Transaction<'_>, review: &TaskEndDto, now: &str) -> Result<Option<String>> {
    let task = &review.task_id;
    // An older Start over can still finish stopping without copying its checkout authority.
    let draft = if review.choice == Some(EndChoice::StartOver) && !review.original {
        Some(copy_draft(tx, task, now)?)
    } else {
        None
    };
    let accepted = super::task_access::accepted_result(tx)?.accepted;
    tx.execute(
        &format!(
            "UPDATE task_ends SET phase='ended',reason=CASE
            WHEN choice='start_over' AND ?2 IS NULL
            THEN 'Ended. Start over could not copy the original folder task. Create a new draft with a separate workspace.'
            WHEN EXISTS(
            SELECT 1 FROM attempts a WHERE a.task_id=?1 AND {accepted})
            THEN 'Ended. The accepted local result and task branch were kept.'
            ELSE 'Ended without accepting a result. Any workspace was kept.' END,
        draft_id=?2,updated_at=?3 WHERE task_id=?1"
        ),
        params![task, draft, now],
    )?;
    tx.execute(
        "UPDATE tasks SET lifecycle='cancelled',attention='none',updated_at=?2 WHERE id=?1",
        params![task, now],
    )?;
    tx.execute("UPDATE controls SET state='cancelled',updated_at=?2 WHERE attempt_id IN
        (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
        AND state IN ('native_running','native_stopping','awaiting_native_evidence','held','switching','recovery_required')",
        params![task,now])?;
    tx.execute(
        "UPDATE single_agent_review_deliveries SET state='abandoned',
        reason='Task ended without accepting a result',updated_at=?2 WHERE task_id=?1
        AND state='launched'",
        params![task, now],
    )?;
    tx.execute("UPDATE workflow_result_bindings SET state='superseded',state_reason='Task ended',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
        AND state NOT IN ('accepted','superseded','changes_requested')",params![task,now])?;
    tx.execute(
        "UPDATE workspaces SET state='abandoned',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND (state='recovery_required' OR (state='reserved' AND EXISTS(
            SELECT 1 FROM rework_intents i WHERE i.new_attempt_id=workspaces.attempt_id
             AND i.state IN ('materializing','recovery_required'))))",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE rework_intents SET state='cancelled',updated_at=?2 WHERE new_attempt_id IN
        (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
        AND state IN ('paused','reserved','materializing','recovery_required')",
        params![task, now],
    )?;
    // These nonterminal rows can reach this point only with positive prior-boot evidence.
    tx.execute("UPDATE sessions SET status='exited',readiness_state='unknown',desired_running=0,
        exit_json=json_set(coalesce(exit_json,'{}'),'$.process_group_quiescent',json('true'),
            '$.source','task_end_verified_reboot','$.end_id',?3),updated_at=?2
        WHERE role_generation_id IN (SELECT g.id FROM role_generations g JOIN task_end_attempts e
            ON e.attempt_id=g.attempt_id WHERE e.task_id=?1)
        AND status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')",
        params![task,now,review.end_id])?;
    tx.execute(
        "UPDATE check_runs SET status='reconciled_cancelled',finished_at=?2,
        evidence_json=json_set(evidence_json,'$.end_after_verified_reboot',?3)
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
        AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous')",
        params![task, now, review.end_id],
    )?;
    tx.execute(
        "UPDATE role_generations SET status='revoked',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND status NOT IN ('exited','replaced','revoked','launch_failed')",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE review_requests SET delivery_state='abandoned',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND delivery_state IN ('reserved','delivered') AND verdict IS NULL",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE switch_intents SET state='cancelled',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND state NOT IN ('completed','cancelled','rejected','superseded','dispatched')",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE recovery_records SET state='resolved_quiescent',resolved_at=?2,updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
        AND state='attention_required'",
        params![task, now],
    )?;
    tx.execute("UPDATE attempts SET status='cancelled',updated_at=?2
        WHERE id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND NOT EXISTS(SELECT 1 FROM trip_runtime_probes WHERE attempt_id=attempts.id AND state='published')
          AND status NOT IN ('done','cancelled','reworked','failed')",params![task,now])?;
    tx.execute(
        "UPDATE claims SET state='cancelled',updated_at=?2
        WHERE attempt_id IN (SELECT attempt_id FROM task_end_attempts WHERE task_id=?1)
          AND state IN ('reserved','running','stopping','unknown')",
        params![task, now],
    )?;
    tx.execute(
        "UPDATE task_branch_owners SET state='retained'
        WHERE task_id=?1 AND state IN ('reserved','owned')",
        [task],
    )?;
    Ok(draft)
}

pub(crate) fn copy_draft(tx: &Transaction<'_>, task: &str, now: &str) -> Result<String> {
    super::require_workspace_execution_supported(tx, task)?;
    let (project,title,description,criteria,priority):(String,String,String,String,i64) = tx.query_row(
        "SELECT project_id,title,description,acceptance_criteria_json,priority FROM tasks WHERE id=?1",
        [task], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let criteria: Vec<String> = serde_json::from_str(&criteria)?;
    let draft = super::insert_task_rows(
        tx,
        &project,
        &title,
        &description,
        &criteria,
        priority,
        &Value::Null,
        None,
        false,
        now,
    )?;
    tx.execute("INSERT INTO task_starting_branches(task_id,branch,selected_tip)
        SELECT ?2,branch,selected_tip FROM task_starting_branches WHERE task_id=?1
        ON CONFLICT(task_id) DO UPDATE SET branch=excluded.branch,selected_tip=excluded.selected_tip",
        params![task,draft])?;
    tx.execute(
        "UPDATE tasks SET role_overrides_json=(SELECT role_overrides_json FROM tasks WHERE id=?1)
        WHERE id=?2",
        params![task, draft],
    )?;
    tx.execute(
        "INSERT INTO role_settings(id,task_id,role,revision,config_json,created_at)
        SELECT lower(hex(randomblob(16))),?2,r.role,1,r.config_json,?3 FROM role_settings r
        WHERE r.task_id=?1 AND r.revision=(SELECT max(revision) FROM role_settings
            WHERE task_id=?1 AND role=r.role)",
        params![task, draft, now],
    )?;
    tx.execute("INSERT INTO task_workflow_selections(task_id,family,definition_id,execution_config_revision_id,
        profile_revision_id,check_ids_json,selection_revision,selection_hash,admission_state,created_at,updated_at,
        workspace_mode,preset,reviewer_profile_revision_id,allow_parallel)
        SELECT ?2,family,definition_id,execution_config_revision_id,profile_revision_id,check_ids_json,
        1,selection_hash,'draft',?3,?3,workspace_mode,preset,reviewer_profile_revision_id,allow_parallel
        FROM task_workflow_selections WHERE task_id=?1",params![task,draft,now])?;
    tx.execute(
        "INSERT INTO task_dependencies(task_id,depends_on_task_id,created_at)
        SELECT ?2,depends_on_task_id,?3 FROM task_dependencies WHERE task_id=?1",
        params![task, draft, now],
    )?;
    Ok(draft)
}
