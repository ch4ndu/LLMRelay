use super::terms::{has_companion, Access, Choices, Grant};
use super::{access_binding, grant_row, json_hash, Scope, WorkspaceSource};
use crate::provider_compatibility::BundleSet;
use crate::workspace::reservation;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

const CHANGED: &str = "Task permissions changed. Review the task before continuing.";

// A binding identifies the inspection. Only the decision for the requested
// action can authorize use of the grant.
pub(crate) struct LimitedAccess {
    id: String,
    binding: String,
    choices: Choices,
    scope: Scope,
}

/// How a limited grant bears on the attempt's checks. Only `Live` can support
/// a task-granted launch.
pub(crate) enum LimitedCheck {
    Live(LimitedAccess),
    /// The attempt waits at its current check. This proves the wait only.
    Held(LimitedAccess),
    /// A person withdrew the grant, then continued the attempt themselves or
    /// allowed the Single agent check that was already waiting. Inspection also
    /// reports a running TRIP attempt that nobody continued. Only a later
    /// decision for the exact check can authorize a run.
    Withdrawn(String),
}

// Bind the wait to the current candidate, selection and check. The release
// owner still decides whether the reason for the wait has ended.
const CHECK_WAIT: &str = "SELECT EXISTS(
    SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
    JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
    JOIN audit_events e ON e.entity_kind='attempt' AND e.entity_id=a.id AND e.created_at>=a.updated_at
    WHERE a.id=?1 AND a.status='needs_input' AND t.attention='needs_input'
      AND t.lifecycle IN ('in_progress','validation') AND t.archived_at IS NULL
      AND a.candidate_hash IS NOT NULL
      AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
        AND state NOT IN ('rejected','finished','cancelled','superseded'))
      AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
      AND (json_extract(e.detail_json,'$.check_run_id') IS NULL OR EXISTS(
        SELECT 1 FROM check_runs r WHERE r.id=json_extract(e.detail_json,'$.check_run_id')
          AND r.attempt_id=a.id AND r.candidate_hash=a.candidate_hash))
      AND ((a.phase='checks'
          AND e.rowid=(SELECT max(rowid) FROM audit_events WHERE entity_kind='attempt'
            AND entity_id=a.id AND event_code='attempt.attention.changed')
          AND json_extract(e.detail_json,'$.attention')='needs_input'
          AND json_extract(e.detail_json,'$.reason') IN ('check_needs_approval','check_files_unavailable',
            'check_not_started','check_interrupted','check_evidence_incomplete','check_failed',
            'check_uncertain','manager_confirmation_missing')
          AND json_extract(e.detail_json,'$.candidate')=a.candidate_hash
          AND json_extract(e.detail_json,'$.revision')=a.selected_checks_revision
          AND (json_extract(e.detail_json,'$.check_id') IS NULL OR EXISTS(
            SELECT 1 FROM trip_selected_checks s WHERE s.attempt_id=a.id AND s.required=1
              AND s.revision=a.selected_checks_revision
              AND s.check_id=json_extract(e.detail_json,'$.check_id'))))
        OR (a.phase='awaiting_checks'
          AND e.rowid=(SELECT max(rowid) FROM audit_events WHERE entity_kind='attempt'
            AND entity_id=a.id AND event_code='single_agent.attempt.held')
          AND EXISTS(SELECT 1 FROM workflow_result_bindings b JOIN workflow_check_selections s
              ON s.attempt_id=b.attempt_id AND s.revision=b.selected_check_revision
            WHERE b.attempt_id=a.id AND b.state='awaiting_checks' AND b.candidate_hash=a.candidate_hash
              AND s.check_id=json_extract(e.detail_json,'$.check_id')
              AND coalesce(json_extract(e.detail_json,'$.result_binding_id'),b.id)=b.id
              AND coalesce(json_extract(e.detail_json,'$.snapshot_id'),b.snapshot_id)=b.snapshot_id))))";

const RUNNING_UNPAUSED: &str = "SELECT EXISTS(
    SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
    JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready'
    WHERE a.id=?1 AND a.status='running' AND t.archived_at IS NULL
      AND t.lifecycle IN ('in_progress','validation')
      AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
      AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
        AND state NOT IN ('rejected','finished','cancelled','superseded'))
      AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required'))";

// Row order proves the sequence. Clocks cannot. A person's Continue is an
// applied control, a Single agent resume or an individual restart resume. Retry
// of a waiting TRIP check and Run one step also resume, but never permit a run.
const CONTINUED_AFTER_WITHDRAWAL: &str = "SELECT EXISTS(
    SELECT 1 FROM task_access_grants g JOIN attempts a ON a.id=g.attempt_id AND a.task_id=g.task_id
    JOIN audit_events e ON e.entity_kind='task' AND e.entity_id=g.task_id
      AND e.actor_kind='human' AND e.event_code='human.command.applied'
    JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
    WHERE a.id=?1 AND g.reserved_attempt=a.id AND g.state='revoked'
      AND json_extract(e.detail_json,'$.state')='task_access_revoked'
      AND json_extract(e.detail_json,'$.detail.grant_id')=g.id
      AND (EXISTS(SELECT 1 FROM controls c
          JOIN audit_events request ON request.operation_id=c.requested_operation_id
            AND request.actor_kind='human' AND request.event_code='human.command.applied'
          JOIN audit_events applied ON applied.entity_kind='control' AND applied.entity_id=c.id
            AND applied.event_code='control.applied'
          WHERE c.attempt_id=a.id AND c.kind='continue' AND c.state='finished'
            AND request.rowid>e.rowid AND applied.rowid>e.rowid AND applied.rowid<?2)
        OR EXISTS(SELECT 1 FROM controls c
          JOIN audit_events request ON request.operation_id=c.requested_operation_id
            AND request.actor_kind='human' AND request.event_code='human.command.applied'
          JOIN audit_events applied ON applied.entity_kind='control' AND applied.entity_id=c.id
            AND applied.event_code='control.applied'
          WHERE c.attempt_id=a.id AND c.kind IN ('retry','run_next') AND c.state='finished'
            AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings b WHERE b.attempt_id=a.id AND b.family!='trip')
            AND request.rowid>e.rowid AND applied.rowid>request.rowid AND applied.rowid<?2
            AND json_extract(applied.detail_json,'$.attempt_status')='running'
            AND (c.kind='run_next' OR EXISTS(SELECT 1 FROM audit_events hold
              WHERE hold.rowid=(SELECT max(last.rowid) FROM audit_events last
                  WHERE last.entity_kind='attempt' AND last.entity_id=a.id
                    AND last.event_code='attempt.attention.changed' AND last.rowid<request.rowid)
                AND json_extract(hold.detail_json,'$.attention')='needs_input'
                AND json_type(hold.detail_json,'$.check_id')='text')))
        OR EXISTS(SELECT 1 FROM audit_events resumed
          WHERE resumed.entity_kind='session' AND resumed.event_code='single_agent.resume.reserved'
            AND resumed.actor_kind='human' AND resumed.rowid>e.rowid AND resumed.rowid<?2
            AND resumed.entity_id IN (SELECT s.id FROM sessions s
              JOIN role_generations rg ON rg.id=s.role_generation_id WHERE rg.attempt_id=a.id))
        OR EXISTS(SELECT 1 FROM operation_receipts resumed
          WHERE resumed.actor_key='human_control' AND resumed.operation_kind='restart_resume'
            AND resumed.rowid>r.rowid AND resumed.rowid<?3
            AND json_array_length(resumed.result_json,'$.outcomes')=1
            AND json_extract(resumed.result_json,'$.outcomes[0].state')='resumed'
            AND json_extract(resumed.result_json,'$.outcomes[0].session_id') IN (SELECT s.id FROM sessions s
              JOIN role_generations rg ON rg.id=s.role_generation_id WHERE rg.attempt_id=a.id))))";

const CURRENT_TRIP_CHECKS: &str = "SELECT EXISTS(
    SELECT 1 FROM attempts a WHERE a.id=?1 AND a.phase='checks' AND a.candidate_hash IS NOT NULL
      AND a.id=(SELECT id FROM attempts WHERE task_id=a.task_id ORDER BY created_at DESC,rowid DESC LIMIT 1)
      AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings b WHERE b.attempt_id=a.id AND b.family!='trip'))";

// TRIP receipts name the check, so only its newest decision for this command
// can be matched to the newest receipt.
const DECISION_RECEIPT: &str = "SELECT e.rowid,r.rowid FROM trip_check_authorizations d
    JOIN audit_events e ON e.entity_kind='check_authorization' AND e.entity_id=d.check_id
      AND e.actor_kind='human' AND e.event_code='trip.command.applied'
      AND json_extract(e.detail_json,'$.state')=d.decision
      AND json_extract(e.detail_json,'$.detail.attempt_id')=d.attempt_id
      AND json_extract(e.detail_json,'$.detail.exact_command_hash')=d.exact_command_hash
      AND json_extract(e.detail_json,'$.detail.lifetime')=d.lifetime
    JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
    WHERE d.id=?1 AND d.attempt_id=?2 AND NOT EXISTS(SELECT 1 FROM trip_check_authorizations newer
      WHERE newer.attempt_id=d.attempt_id AND newer.check_id=d.check_id
        AND newer.exact_command_hash=d.exact_command_hash AND newer.rowid>d.rowid)
    ORDER BY e.rowid DESC LIMIT 1";

const WITHDRAWAL: &str = "SELECT e.rowid FROM task_access_grants g
    JOIN attempts a ON a.id=g.attempt_id AND a.task_id=g.task_id
    JOIN audit_events e ON e.entity_kind='task' AND e.entity_id=g.task_id
      AND e.actor_kind='human' AND e.event_code='human.command.applied'
      AND json_extract(e.detail_json,'$.state')='task_access_revoked'
      AND json_extract(e.detail_json,'$.detail.grant_id')=g.id
    JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
    WHERE a.id=?1 AND g.reserved_attempt=a.id AND g.state='revoked'";

// The latest Single agent wait before a decision, if it concerns this check
// and the current result.
const HOLD: &str = "SELECT hold.rowid FROM attempts a
    JOIN workflow_result_bindings b ON b.attempt_id=a.id AND b.state='awaiting_checks'
      AND b.candidate_hash=a.candidate_hash
    JOIN workflow_check_selections s ON s.attempt_id=a.id AND s.revision=b.selected_check_revision
      AND s.check_id=?2
    JOIN audit_events hold ON hold.rowid=(SELECT max(rowid) FROM audit_events
      WHERE entity_kind='attempt' AND entity_id=a.id AND event_code='single_agent.attempt.held'
        AND rowid<?3)
    WHERE a.id=?1 AND a.phase='awaiting_checks'
      AND json_extract(hold.detail_json,'$.check_id')=s.check_id
      AND coalesce(json_extract(hold.detail_json,'$.result_binding_id'),b.id)=b.id
      AND coalesce(json_extract(hold.detail_json,'$.snapshot_id'),b.snapshot_id)=b.snapshot_id";

// A person's Allow once commands that each released a wait themselves.
const CHECK_RELEASES: &str = "SELECT d.id,d.check_id,e.rowid,r.rowid
    FROM workflow_check_authorizations d
    JOIN workflow_result_bindings b ON b.attempt_id=d.attempt_id AND b.state='awaiting_checks'
      AND b.selected_check_revision=d.selected_revision
    JOIN audit_events e ON e.entity_kind='check_authorization' AND e.entity_id=d.id
      AND e.actor_kind='human' AND e.event_code='workflow.command.applied'
      AND json_extract(e.detail_json,'$.state')=d.decision
      AND json_extract(e.detail_json,'$.detail.attempt_id')=d.attempt_id
      AND json_extract(e.detail_json,'$.detail.check_id')=d.check_id
      AND json_extract(e.detail_json,'$.detail.hold_released')=1
    JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
    WHERE d.attempt_id=?1 AND d.decision='authorized' AND d.lifetime='once'";

struct CheckRelease {
    decision: String,
    check: String,
    audit: i64,
    receipt: i64,
}

/// Whether this attempt's limited grant was withdrawn. The link remains so
/// that authority issued before the withdrawal stays invalid.
pub(crate) fn withdrawn(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(LimitedAccess::linked(db, attempt)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE reserved_attempt=?1 AND state='revoked')",
            [attempt],
            |row| row.get::<_, bool>(0),
        )?)
}

fn continued_before(db: &Connection, attempt: &str, audit: i64, receipt: i64) -> Result<bool> {
    Ok(db.query_row(
        CONTINUED_AFTER_WITHDRAWAL,
        params![attempt, audit, receipt],
        |row| row.get(0),
    )?)
}

fn withdrawal(db: &Connection, attempt: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row(WITHDRAWAL, [attempt], |row| row.get(0))
        .optional()?)
}

fn check_hold(db: &Connection, attempt: &str, check: &str, before: i64) -> Result<Option<i64>> {
    Ok(db
        .query_row(HOLD, params![attempt, check, before], |row| row.get(0))
        .optional()?)
}

fn check_releases(db: &Connection, attempt: &str) -> Result<Vec<CheckRelease>> {
    let mut statement = db.prepare(CHECK_RELEASES)?;
    let releases = statement
        .query_map([attempt], |row| {
            Ok(CheckRelease {
                decision: row.get(0)?,
                check: row.get(1)?,
                audit: row.get(2)?,
                receipt: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(releases)
}

// A Single agent check that was already waiting at withdrawal has no Continue.
// A person's Allow once for that wait resumes the attempt instead.
fn initial_wait_released(db: &Connection, attempt: &str, before: i64) -> Result<bool> {
    let Some(withdrawal) = withdrawal(db, attempt)? else {
        return Ok(false);
    };
    for release in check_releases(db, attempt)? {
        if withdrawal < release.audit
            && release.audit < before
            && check_hold(db, attempt, &release.check, release.audit)?
                .is_some_and(|hold| hold < withdrawal)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

// A decision can release only the latest wait. That wait began before the
// withdrawal, or after a person had already resumed the attempt.
fn wait_open_to_person(
    db: &Connection,
    attempt: &str,
    check: &str,
    audit: i64,
    receipt: i64,
) -> Result<bool> {
    let Some(withdrawal) = withdrawal(db, attempt)? else {
        return Ok(false);
    };
    let Some(hold) = check_hold(db, attempt, check, audit)? else {
        return Ok(false);
    };
    Ok(withdrawal < audit
        && (hold < withdrawal
            || continued_before(db, attempt, hold, receipt)?
            || initial_wait_released(db, attempt, hold)?))
}

/// Whether Allow once can release this check's current wait after a withdrawal.
pub(crate) fn withdrawn_wait_current(db: &Connection, attempt: &str, check: &str) -> Result<bool> {
    let waiting: bool = db.query_row(CHECK_WAIT, [attempt], |row| row.get(0))?;
    Ok(waiting && wait_open_to_person(db, attempt, check, i64::MAX, i64::MAX)?)
}

fn check_active(db: &Connection, attempt: &str) -> Result<bool> {
    let waiting: bool = db.query_row(CHECK_WAIT, [attempt], |row| row.get(0))?;
    Ok(waiting || db.query_row(RUNNING_UNPAUSED, [attempt], |row| row.get::<_, bool>(0))?)
}

/// Whether a person continued this attempt after the withdrawal and it can
/// still take a decision.
pub(crate) fn continued_after_withdrawal(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(check_active(db, attempt)? && continued_before(db, attempt, i64::MAX, i64::MAX)?)
}

fn resumed_after_withdrawal(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(continued_before(db, attempt, i64::MAX, i64::MAX)?
        || initial_wait_released(db, attempt, i64::MAX)?)
}

/// Whether the coordinator may inspect a withdrawn attempt's checks to record
/// their hold. This never shows that a person resumed the attempt.
fn withdrawn_checks_inspectable(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(withdrawn(db, attempt)?
        && db.query_row(CURRENT_TRIP_CHECKS, [attempt], |row| row.get::<_, bool>(0))?
        && db.query_row(RUNNING_UNPAUSED, [attempt], |row| row.get::<_, bool>(0))?
        && crate::workflow::attempt_checkout_problem(db, attempt)?.is_none())
}

fn withdrawn_check(
    db: &Connection,
    attempt: &str,
    id: String,
    waiting: bool,
) -> Result<LimitedCheck> {
    let grant = Grant::read(db, &id)?;
    ensure!(grant.attempt == attempt, CHANGED);
    crate::workflow::require_supported_attempt_execution(db, attempt)?;
    let binding = json_hash(&("withdrawn", id, waiting))?;
    Ok(LimitedCheck::Withdrawn(binding))
}

/// Binds a displayed check decision to the withdrawal and the current wait, so
/// a decision prepared before either one cannot be submitted.
pub(crate) fn withdrawal_binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    if !withdrawn(db, attempt)? {
        return Ok(None);
    }
    Ok(Some(db.query_row(
        "SELECT json_array(g.id,CASE WHEN a.status='needs_input' THEN (SELECT e.id FROM audit_events e
             WHERE e.entity_kind='attempt' AND e.entity_id=a.id AND e.event_code='single_agent.attempt.held'
             ORDER BY e.rowid DESC LIMIT 1) END)
         FROM task_access_grants g JOIN attempts a ON a.id=g.reserved_attempt WHERE a.id=?1",
        [attempt],
        |row| row.get(0),
    )?))
}

/// After a withdrawal, a TRIP decision must follow the person's Continue. A
/// Single agent decision must be the Allow once that released the check's own
/// wait. Other attempts keep their ordinary decision rules.
pub(crate) fn exact_decision_current(
    db: &Connection,
    attempt: &str,
    decision: &str,
) -> Result<bool> {
    if !withdrawn(db, attempt)? {
        return Ok(true);
    }
    let receipt: Option<(i64, i64)> = db
        .query_row(DECISION_RECEIPT, params![decision, attempt], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    if let Some((audit, receipt)) = receipt {
        return continued_before(db, attempt, audit, receipt);
    }
    for release in check_releases(db, attempt)? {
        if release.decision == decision {
            return wait_open_to_person(
                db,
                attempt,
                &release.check,
                release.audit,
                release.receipt,
            );
        }
    }
    Ok(false)
}

impl LimitedAccess {
    pub(crate) fn inspect_check(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<Option<LimitedCheck>> {
        Self::inspected(db, bundles, attempt, WorkspaceSource::Review(None))
    }

    pub(crate) fn saved_check(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<Option<LimitedCheck>> {
        Self::inspected(db, bundles, attempt, WorkspaceSource::PendingStart)
    }

    fn inspected(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        source: WorkspaceSource<'_>,
    ) -> Result<Option<LimitedCheck>> {
        if let Some(id) = Self::linked_id(db, attempt)? {
            if withdrawn_checks_inspectable(db, attempt)? {
                return Ok(Some(withdrawn_check(db, attempt, id, false)?));
            }
        }
        Self::check(db, bundles, attempt, source)
    }

    pub(super) fn check(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        source: WorkspaceSource<'_>,
    ) -> Result<Option<LimitedCheck>> {
        let Some(id) = Self::linked_id(db, attempt)? else {
            return Ok(None);
        };
        let waiting: bool = db.query_row(CHECK_WAIT, [attempt], |row| row.get(0))?;
        if withdrawn(db, attempt)? {
            let usable = waiting
                || db.query_row(RUNNING_UNPAUSED, [attempt], |row| row.get::<_, bool>(0))?;
            ensure!(usable && resumed_after_withdrawal(db, attempt)?, CHANGED);
            return Ok(Some(withdrawn_check(db, attempt, id, waiting)?));
        }
        if !waiting {
            return Ok(Self::read(db, bundles, attempt, source, true)?.map(LimitedCheck::Live));
        }
        ensure!(
            crate::workflow::attempt_checkout_problem(db, attempt)?.is_none(),
            CHANGED
        );
        Ok(Self::read(db, bundles, attempt, source, false)?.map(LimitedCheck::Held))
    }

    pub(super) fn linked_id(db: &Connection, attempt: &str) -> Result<Option<String>> {
        let id: Option<String> = db
            .query_row(
                "SELECT id FROM task_access_grants WHERE reserved_attempt=?1",
                [attempt],
                |row| row.get(0),
            )
            .optional()?;
        match id {
            Some(id) if has_companion(db, &id)? => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    pub(crate) fn linked(db: &Connection, attempt: &str) -> Result<bool> {
        Ok(Self::linked_id(db, attempt)?.is_some())
    }

    // Tie even a pending human response to its original invocation. A link is
    // retained after revocation and does not authorize a command.
    pub(crate) fn invocation_link(db: &Connection, attempt: &str) -> Result<Option<String>> {
        let Some(id) = Self::linked_id(db, attempt)? else {
            return Ok(None);
        };
        Ok(Some(db.query_row(
            "SELECT json_array(g.id,g.scope_hash,g.state,t.version) FROM task_access_grants g
             JOIN tasks t ON t.id=g.task_id WHERE g.id=?1",
            [id],
            |r| r.get(0),
        )?))
    }

    pub(crate) fn inspect(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<Option<Self>> {
        Self::read(db, bundles, attempt, WorkspaceSource::Review(None), true)
    }

    pub(crate) fn saved(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<Option<Self>> {
        Self::read(db, bundles, attempt, WorkspaceSource::PendingStart, true)
    }

    // A person's Continue can inspect a paused target. Its fingerprint binds
    // running eligibility, but only the action owner can authorize the work.
    pub(crate) fn target_binding(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<Option<String>> {
        if !super::active_reservation(db, attempt)? {
            return Ok(None);
        }
        let access = Self::read(db, bundles, attempt, WorkspaceSource::PendingStart, false)?
            .context(CHANGED)?;
        Ok(Some(access.binding))
    }

    pub(super) fn read(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        source: WorkspaceSource<'_>,
        running: bool,
    ) -> Result<Option<Self>> {
        let Some(id) = Self::linked_id(db, attempt)? else {
            return Ok(None);
        };
        let row = grant_row(db, attempt, running)?.context(CHANGED)?;
        ensure!(row.0 == id, CHANGED);
        crate::workflow::require_supported_attempt_execution(db, attempt)?;
        let grant = Grant::read(db, &id)?;
        let (task, base) = reservation::pin_binding(db, attempt)?.context(CHANGED)?;
        ensure!(task == grant.task && grant.attempt == attempt, CHANGED);
        let owner: String = db.query_row(
            "SELECT json_array(t.version,w.id,w.worktree_head,o.generation,o.branch,o.head)
             FROM workspaces w JOIN task_branch_owners o ON o.workspace_id=w.id
             JOIN tasks t ON t.id=o.task_id JOIN attempts a ON a.id=w.attempt_id
             WHERE w.attempt_id=?1 AND o.attempt_id=?1 AND t.id=?2
               AND ((o.state='owned' AND w.state='ready') OR
                 (a.status='workspace_reserved' AND w.state='reserved' AND o.state IN ('reserved','owned')
                   AND w.worktree_head=a.base_revision AND o.head=a.base_revision
                   AND EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id AND c.task_id=t.id
                     AND c.repository_identity=w.repository_identity AND c.state='reserved')))
               AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
               AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
               AND (a.phase!='implementation' OR EXISTS(
                 SELECT 1 FROM trip_structured_plans p WHERE p.id=a.structured_plan_id
                   AND p.attempt_id=a.id AND p.plan_hash=a.plan_hash AND p.approved_at=a.plan_approved_at
                   AND p.implementation_authorized_at IS NOT NULL))
               AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND intent IS NOT NULL)
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=?1 AND state='attention_required')",
            [attempt, &task],
            |r| r.get(0),
        )?;
        if matches!(source, WorkspaceSource::Review(_)) {
            reservation::require_source(db, &task, &base)?;
            crate::workspace::branch::verify_active(db, attempt)?;
        }
        let scope = Scope::build(db, &task, grant.version, false, source)?;
        let Access::Limited(choices) = grant.verify_scope(db, bundles, &scope)? else {
            anyhow::bail!(CHANGED)
        };
        let binding = json_hash(&(
            access_binding(db, attempt, row, scope.folder.clone())?,
            owner,
            base,
        ))?;
        Ok(Some(Self {
            id,
            binding,
            choices,
            scope,
        }))
    }

    pub(crate) fn binding(&self) -> &str {
        &self.binding
    }

    fn access(&self) -> Access {
        Access::Limited(self.choices)
    }

    pub(super) fn projection(&self) -> serde_json::Value {
        serde_json::json!({"state":"active","grant_id":self.id,"choices":self.choices,
            "starts_in_manual":self.access().bypasses_manual()})
    }

    pub(super) fn progression_grant(&self) -> Option<&str> {
        (!self.scope.single && self.access().reviewed_trip()).then_some(self.id.as_str())
    }

    pub(super) fn resumes_automatically(&self) -> bool {
        self.choices.resumes_automatically()
    }

    pub(crate) fn allows_command_rules(&self) -> bool {
        !self.access().covers_commands()
    }

    pub(crate) fn command_grant(&self) -> Option<&str> {
        self.access().covers_commands().then_some(self.id.as_str())
    }

    pub(crate) fn check_grant(&self, single: bool, check: &str) -> Option<&str> {
        (self.access().covers_checks()
            && single == self.scope.single
            && self.scope.checks.iter().any(|row| row[2] == check))
        .then_some(self.id.as_str())
    }
}
