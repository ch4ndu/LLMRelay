use super::terms::{Grant, Handoff};
use super::{json_hash, WorkspaceSource};
use crate::delivery::target::gate;
use crate::domain::{OperationResult, RoleKind};
use crate::store::Store;
use crate::workspace::{branch, reservation};
use anyhow::{ensure, Context, Error, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const WITHDRAWN: &str = "local_acceptance_withdrawn";

/// Why the service left a result to a person. It never carries error text or paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Refusal {
    #[error(
        "The choice for a local decision ended before the handoff. Review the result yourself."
    )]
    Withdrawn,
    #[error(
        "The task permission could not be confirmed. Review the task access, then the result."
    )]
    Permission,
    #[error("The task changed after the handoff. Review the result yourself.")]
    Task,
    #[error("The task workspace or branch could not be confirmed. Check the workspace, then review the result.")]
    Workspace,
    #[error("Files or commits could not be matched to the reviewed result. Compare them before deciding.")]
    Files,
    #[error("The plan or Manager conformance could not be confirmed. Review the result yourself.")]
    Plan,
    #[error(
        "An independent review is missing or no longer current. Check the reviews before deciding."
    )]
    Review,
    #[error("A required check has no current passing result. Open Checks before deciding.")]
    Checks,
    #[error("The permission used for a required check could not be confirmed. Open Checks before deciding.")]
    CheckPermission,
    #[error("The Manager's handoff could not be confirmed. Review the result yourself.")]
    Manager,
    #[error("A request, exception or recovery is still open. Resolve it before deciding.")]
    Hold,
    #[error(
        "The project setup or workflow files could not be confirmed. Check the project setup."
    )]
    Setup,
    #[error(
        "The starting commit or a prerequisite could not be confirmed. Check them before deciding."
    )]
    Target,
    #[error("The saved evidence could not be read completely. Review the result yourself.")]
    Unconfirmed,
}

impl Refusal {
    /// A shared database failure is not a refusal, so it returns as an error.
    pub(crate) fn from_error(error: Error) -> Result<Self> {
        if crate::coordinator::shared_infrastructure_failure(&error) {
            return Err(error);
        }
        Ok(error.downcast_ref().copied().unwrap_or(Self::Unconfirmed))
    }
}

/// One saved TRIP result that a person allowed the service to accept locally.
pub(crate) struct LocalResult {
    grant: String,
    pub(crate) task: String,
    pub(crate) attempt: String,
    version: i64,
    pub(crate) snapshot: String,
    candidate: String,
    evidence: String,
}

impl LocalResult {
    pub(crate) fn reserved(db: &Connection, attempt: &str) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_local_acceptance
             WHERE reserved_attempt=?1 AND disposition='reserved')",
            [attempt],
            |row| row.get(0),
        )?)
    }

    /// The handoff proceeds to the person's review whether or not this binds.
    pub(crate) fn bind(
        tx: &Transaction<'_>,
        store: &Store,
        attempt: &str,
        handoff_result: &str,
        now: &str,
    ) -> Result<()> {
        let saved: Option<(Self, String)> = tx
            .query_row(
                "SELECT l.grant_id,t.id,a.id,t.version,a.accepted_snapshot_id,a.candidate_hash,l.disposition
                 FROM task_local_acceptance l JOIN tasks t ON t.id=l.task_id
                 JOIN attempts a ON a.id=l.reserved_attempt AND a.task_id=t.id
                 WHERE a.id=?1 AND NOT EXISTS(SELECT 1 FROM audit_events WHERE entity_kind='task'
                   AND entity_id=t.id AND event_code='task_access.local_declined'
                   AND json_extract(detail_json,'$.grant_id')=l.grant_id)",
                [attempt],
                |row| {
                    Ok((
                        Self {
                            grant: row.get(0)?,
                            task: row.get(1)?,
                            attempt: row.get(2)?,
                            version: row.get(3)?,
                            snapshot: row.get(4)?,
                            candidate: row.get(5)?,
                            evidence: String::new(),
                        },
                        row.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((result, disposition)) = saved else {
            return Ok(());
        };
        let refusal = if disposition == "reserved" {
            match result.bind_reserved(tx, store, handoff_result) {
                Ok(()) => return Ok(()),
                Err(error) => Refusal::from_error(error)?,
            }
        } else {
            Refusal::Withdrawn
        };
        tx.execute(
            "UPDATE task_local_acceptance SET disposition='retired'
             WHERE grant_id=?1 AND disposition='reserved'",
            [&result.grant],
        )?;
        result.record_refusal(tx, "handoff", refusal, now)
    }

    fn bind_reserved(
        &self,
        tx: &Transaction<'_>,
        store: &Store,
        handoff_result: &str,
    ) -> Result<()> {
        let mut handoff = Handoff {
            grant: &self.grant,
            attempt: &self.attempt,
            review_version: self.version + 1,
            snapshot: &self.snapshot,
            candidate: &self.candidate,
            evidence_hash: "",
        };
        handoff.ready(tx, store)?;
        let (evidence, handoff_id) = evidence(tx, &self.attempt)?;
        ensure!(handoff_id == handoff_result, Refusal::Manager);
        handoff.evidence_hash = &evidence;
        handoff.bind(tx, store)
    }

    pub(crate) fn next(db: &Connection) -> Result<Option<Self>> {
        Self::pending(db, None)
    }

    pub(super) fn pending(db: &Connection, grant: Option<&str>) -> Result<Option<Self>> {
        Ok(db
            .query_row(
                "SELECT grant_id,task_id,reserved_attempt,task_version,snapshot_id,candidate_hash,evidence_hash
                 FROM task_local_acceptance WHERE disposition='pending' AND (?1 IS NULL OR grant_id=?1)
                 ORDER BY rowid LIMIT 1",
                [grant],
                |row| {
                    Ok(Self {
                        grant: row.get(0)?,
                        task: row.get(1)?,
                        attempt: row.get(2)?,
                        version: row.get(3)?,
                        snapshot: row.get(4)?,
                        candidate: row.get(5)?,
                        evidence: row.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Reads Git. Keep it off the write transaction.
    pub(crate) fn inspect(&self, db: &Connection, store: &Store) -> Result<()> {
        self.recheck(db, store)?;
        ensure!(
            reservation::pinned(db, &self.attempt)
                .context(Refusal::Workspace)?
                .is_some(),
            Refusal::Workspace
        );
        Grant::read(db, &self.grant)?
            .verify(
                db,
                &store.compatibility_bundles,
                WorkspaceSource::Review(None),
            )
            .context(Refusal::Permission)?;
        Ok(())
    }

    pub(crate) fn recheck(&self, db: &Connection, store: &Store) -> Result<()> {
        let handoff = Handoff {
            grant: &self.grant,
            attempt: &self.attempt,
            review_version: self.version,
            snapshot: &self.snapshot,
            candidate: &self.candidate,
            evidence_hash: &self.evidence,
        };
        ensure!(
            handoff.pending(db, store)? && evidence(db, &self.attempt)?.0 == self.evidence,
            Refusal::Task
        );
        Ok(())
    }

    pub(crate) fn accept(
        &self,
        tx: &Transaction<'_>,
        owner: branch::Owner,
        now: &str,
    ) -> Result<String> {
        let operation = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO task_local_acceptance_receipts(operation_id,grant_id,task_id,attempt_id,snapshot_id,
               candidate_hash,evidence_hash,actor_kind,reviewed_version,accepted_version,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,'service',?8,?8+1,?9)",
            params![
                operation,
                self.grant,
                self.task,
                self.attempt,
                self.snapshot,
                self.candidate,
                self.evidence,
                self.version,
                now
            ],
        )?;
        ensure!(self.retire(tx)?, Refusal::Task);
        ensure!(
            tx.execute(
                "UPDATE tasks SET lifecycle='done',attention='none',version=version+1,updated_at=?3
                 WHERE id=?1 AND version=?2 AND lifecycle='awaiting_review'
                   AND attention='needs_human_review' AND archived_at IS NULL",
                params![self.task, self.version, now],
            )? == 1
                && tx.execute(
                    "UPDATE attempts SET status='done',updated_at=?2
                     WHERE id=?1 AND status='running' AND phase='awaiting_human_review'
                       AND human_acceptance_at IS NULL",
                    params![self.attempt, now],
                )? == 1,
            Refusal::Task
        );
        tx.execute(
            "UPDATE role_credentials SET revoked_at=?1 WHERE revoked_at IS NULL
               AND role_generation_id IN (SELECT id FROM role_generations WHERE attempt_id=?2)",
            params![now, self.attempt],
        )?;
        tx.execute(
            "UPDATE role_generations SET status='stopping',updated_at=?1
             WHERE attempt_id=?2 AND status IN ('launch_reserved','running')",
            params![now, self.attempt],
        )?;
        branch::accept(tx, &self.attempt, now, Some(owner)).context(Refusal::Workspace)?;
        self.audit(
            tx,
            &operation,
            "task_access.local_accepted",
            self.version + 1,
            json!({"evidence_hash":self.evidence}),
            now,
        )?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM locally_accepted_results r
                   JOIN tasks t ON t.id=r.task_id AND t.lifecycle='done'
                   JOIN attempts a ON a.id=r.attempt_id AND a.status='done'
                 WHERE r.operation_id=?1 AND r.task_id=?2 AND r.attempt_id=?3)",
                params![operation, self.task, self.attempt],
                |row| row.get::<_, bool>(0),
            )?,
            Refusal::Task
        );
        Ok(operation)
    }

    /// Leaves the task waiting for its person. False means another decision won.
    pub(crate) fn decline(
        &self,
        tx: &Transaction<'_>,
        refusal: Refusal,
        now: &str,
    ) -> Result<bool> {
        if !self.retire(tx)? {
            return Ok(false);
        }
        self.record_refusal(tx, "decision", refusal, now)?;
        Ok(true)
    }

    /// A person ends the pending decision. The result keeps waiting for their review.
    pub(super) fn withdraw(
        tx: &Transaction<'_>,
        operation: &str,
        task: &str,
        version: i64,
        grant: &str,
    ) -> Result<Option<OperationResult>> {
        let withdrawn = tx.execute(
            "UPDATE task_local_acceptance SET disposition='retired'
             WHERE grant_id=?1 AND task_id=?2 AND task_version=?3 AND disposition='pending'
               AND EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND version=?3
                 AND lifecycle='awaiting_review' AND archived_at IS NULL)",
            params![grant, task, version],
        )?;
        if withdrawn == 0 {
            return Ok(None);
        }
        let mut result =
            crate::workflow::result(operation, "task", task.to_owned(), Some(version), WITHDRAWN);
        result.detail = json!({"grant_id":grant});
        Ok(Some(result))
    }

    fn record_refusal(
        &self,
        tx: &Transaction<'_>,
        stage: &str,
        refusal: Refusal,
        now: &str,
    ) -> Result<()> {
        self.audit(
            tx,
            &uuid::Uuid::new_v4().to_string(),
            "task_access.local_declined",
            self.version,
            json!({"stage":stage,"reason":refusal,"message":refusal.to_string()}),
            now,
        )
    }

    fn retire(&self, tx: &Transaction<'_>) -> Result<bool> {
        Ok(tx.execute(
            "UPDATE task_local_acceptance SET disposition='retired'
             WHERE grant_id=?1 AND reserved_attempt=?2 AND disposition='pending' AND task_version=?3
               AND snapshot_id=?4 AND candidate_hash=?5 AND evidence_hash=?6",
            params![
                self.grant,
                self.attempt,
                self.version,
                self.snapshot,
                self.candidate,
                self.evidence
            ],
        )? == 1)
    }

    fn audit(
        &self,
        tx: &Transaction<'_>,
        operation: &str,
        event: &str,
        new_version: i64,
        mut detail: Value,
        now: &str,
    ) -> Result<()> {
        detail["grant_id"] = json!(self.grant);
        detail["attempt_id"] = json!(self.attempt);
        detail["snapshot_id"] = json!(self.snapshot);
        detail["candidate_hash"] = json!(self.candidate);
        tx.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,
               old_version,new_version,detail_json,created_at)
             VALUES(?1,?2,'service',?3,'task',?4,?5,?6,?7,?8)",
            params![
                uuid::Uuid::new_v4().to_string(),
                operation,
                event,
                self.task,
                self.version,
                new_version,
                detail.to_string(),
                now
            ],
        )?;
        Ok(())
    }
}

/// SQL over an `attempts a` row. `identity` is the person's timestamp or the service operation.
pub(crate) struct AcceptedResult {
    pub accepted: &'static str,
    pub identity: &'static str,
}

/// Readers that need a person's decision must keep using `human_acceptance_at` instead.
pub(crate) fn accepted_result(db: &Connection) -> rusqlite::Result<AcceptedResult> {
    // A read-only inspection can precede the first writable open that installs the view.
    let installed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='locally_accepted_results')",
        [],
        |row| row.get(0),
    )?;
    Ok(if installed {
        AcceptedResult {
            accepted: "(a.human_acceptance_at IS NOT NULL
                OR EXISTS(SELECT 1 FROM locally_accepted_results l WHERE l.attempt_id=a.id))",
            identity: "coalesce(a.human_acceptance_at,
                (SELECT l.operation_id FROM locally_accepted_results l WHERE l.attempt_id=a.id))",
        }
    } else {
        AcceptedResult {
            accepted: "a.human_acceptance_at IS NOT NULL",
            identity: "a.human_acceptance_at",
        }
    })
}

/// False for a read-only state that no writable open has extended yet.
pub(crate) fn records_local_decisions(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='task_local_acceptance_receipts')",
        [],
        |row| row.get(0),
    )
}

pub(crate) fn accepted_locally_at(db: &Connection, attempt: &str) -> Result<Option<String>> {
    if !records_local_decisions(db)? {
        return Ok(None);
    }
    Ok(db
        .prepare_cached(
            "SELECT r.created_at FROM task_local_acceptance_receipts r
             JOIN locally_accepted_results l ON l.operation_id=r.operation_id
             JOIN tasks t ON t.id=r.task_id AND t.lifecycle='done'
             JOIN attempts a ON a.id=r.attempt_id AND a.status='done'
             WHERE r.attempt_id=?1",
        )?
        .query_row([attempt], |row| row.get(0))
        .optional()?)
}

pub(super) fn withdrawn(db: &Connection, task: &str, grant: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events e JOIN tasks t ON t.id=e.entity_id AND t.version=e.new_version
         WHERE e.entity_kind='task' AND e.entity_id=?1 AND e.event_code='human.command.applied'
           AND e.actor_kind='human' AND json_valid(e.detail_json)
           AND e.detail_json->>'$.state'=?3 AND e.detail_json->>'$.detail.grant_id'=?2)",
        params![task, grant, WITHDRAWN],
        |row| row.get(0),
    )
}

/// The one refusal that still describes the result waiting for a person.
pub(super) fn declined(
    db: &Connection,
    grant: &str,
    attempt: &str,
) -> Result<Option<(Refusal, String)>> {
    let mut statement = db.prepare_cached(
        "WITH refused AS MATERIALIZED (
           SELECT e.created_at,e.new_version AS version,e.detail_json AS detail
           FROM attempts a JOIN audit_events e ON e.entity_kind='task' AND e.entity_id=a.task_id
           WHERE a.id=?2 AND e.event_code='task_access.local_declined' AND e.actor_kind='service'
             AND e.old_version=e.new_version AND json_valid(e.detail_json))
         SELECT CAST(r.detail->>'$.reason' AS TEXT),r.created_at
         FROM refused r JOIN attempts a ON a.id=?2 JOIN tasks t ON t.id=a.task_id
         JOIN task_local_acceptance l ON l.grant_id=?1 AND l.reserved_attempt=a.id AND l.disposition='retired'
         WHERE t.lifecycle='awaiting_review' AND t.attention='needs_human_review'
           AND a.phase='awaiting_human_review' AND a.status='running'
           AND r.detail->>'$.grant_id'=l.grant_id AND r.detail->>'$.attempt_id'=a.id
           AND r.detail->>'$.snapshot_id'=a.accepted_snapshot_id
           AND r.detail->>'$.candidate_hash'=a.candidate_hash
           AND t.version=CASE r.detail->>'$.stage' WHEN 'decision' THEN r.version
             WHEN 'handoff' THEN r.version+1 END",
    )?;
    let refusals = statement
        .query_map([grant, attempt], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<(Option<String>, String)>>>()?;
    let [(reason, at)] = refusals.as_slice() else {
        return Ok(None);
    };
    Ok(serde_json::from_value(json!(reason))
        .ok()
        .map(|reason| (reason, at.clone())))
}

fn evidence(db: &Connection, attempt: &str) -> Result<(String, String)> {
    ensure!(
        crate::store::failure_stop_fence(db, attempt)?.is_none()
            && crate::store::provider_failure_hold_in_attempt(db, attempt)?.is_none(),
        Refusal::Hold
    );
    let (_, plan_request) = review(db, attempt, "plan", RoleKind::PlanReviewer)?;
    let (_, code_request) = review(db, attempt, "code", RoleKind::CodeReviewer)?;
    let (final_id, final_request) = review(db, attempt, "final", RoleKind::FinalReviewer)?;
    let (result, manager) = handoff(db, attempt, &final_id)?;
    let result_facts = result_facts(db, attempt)?;
    let check_permission =
        crate::checks::local_check_proof(db, attempt)?.ok_or(Refusal::CheckPermission)?;
    let hash = json_hash(&(
        "task_local_acceptance_v1",
        plan_request,
        code_request,
        final_request,
        manager,
        result_facts,
        check_permission,
    ))?;
    Ok((hash, result))
}

fn result_facts(db: &Connection, attempt: &str) -> Result<String> {
    let sql = format!(
        "SELECT a.candidate_hash,json_array(a.id,a.task_id,a.base_revision,a.configuration_revision,
             a.configuration_hash,a.scope_hash,a.plan_hash,a.plan_approved_at,a.candidate_hash,
             a.accepted_snapshot_id,a.final_repair_round,a.selected_checks_revision,p.id,p.plan_json,
             p.profile_revision_id,p.review_request_id,p.reviewed_at,p.implementation_authorized_at,
             c.id,c.revision,c.config_hash,c.submitted_by_generation_id,o.generation,d.generation,
             (SELECT json_group_array(json_array(l.id,l.state,l.receipt_json) ORDER BY l.id)
                FROM implementation_lanes l WHERE l.attempt_id=a.id),
             (SELECT json_group_array(json_array(s.check_id,
                 (SELECT json_array(c.id,c.inputs_hash,c.finished_at) FROM check_runs c
                   WHERE c.attempt_id=a.id AND c.candidate_hash=a.candidate_hash
                     AND c.selected_check_revision=s.revision AND c.check_id=s.check_id {run}))
                 ORDER BY s.check_id)
                FROM trip_selected_checks s WHERE s.attempt_id=a.id AND s.revision=a.selected_checks_revision)),
           NOT EXISTS(SELECT 1 FROM trip_progression_decisions WHERE attempt_id=a.id AND action='waive')
           AND NOT EXISTS(SELECT 1 FROM trip_unsettled_reviews WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
             AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
           AND NOT EXISTS(SELECT 1 FROM guidance_messages WHERE attempt_id=a.id AND state='queued'
             AND coalesce(reason,'') NOT GLOB 'engine_*')
           AND NOT EXISTS(SELECT 1 FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
             WHERE g.attempt_id=a.id AND r.outcome IN ('blocked','needs_input') AND r.consumed_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=r.id))
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN task_branch_owners o ON o.attempt_id=a.id JOIN delivery_workspaces d ON d.workspace_id=o.workspace_id
         JOIN trip_project_state ps ON ps.project_id=t.project_id
         JOIN trip_structured_plans p ON p.id=a.structured_plan_id AND p.attempt_id=a.id
           AND p.plan_hash=a.plan_hash AND p.profile_revision_id=ps.active_config_revision_id
           AND p.workflow_id=a.workflow_version AND p.reviewed_at IS NOT NULL
           AND p.approved_at=a.plan_approved_at AND p.implementation_authorized_at IS NOT NULL
         JOIN trip_config_revisions config ON config.id=p.profile_revision_id
         JOIN trip_conformance_receipts c ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision
           AND c.candidate_hash=a.candidate_hash AND c.config_hash=config.configuration_hash
         JOIN role_generations manager ON manager.id=c.submitted_by_generation_id
           AND manager.attempt_id=a.id AND manager.role='manager'
         WHERE a.id=?1
           AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=a.task_id AND n.rowid>a.rowid)
           AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=a.id AND required=1 AND state!='yielded')
           AND NOT EXISTS(SELECT 1 FROM trip_selected_checks s WHERE s.attempt_id=a.id
             AND s.revision=a.selected_checks_revision AND s.required=1 AND NOT EXISTS(
               SELECT 1 FROM json_each(p.plan_json,'$.verification_matrix') v WHERE v.value->>'check_id'=s.check_id))
           AND NOT EXISTS(SELECT 1 FROM json_each(p.plan_json,'$.verification_matrix') v WHERE NOT EXISTS(
             SELECT 1 FROM trip_selected_checks s JOIN trip_verification_checks vc ON vc.id=s.check_id
             WHERE s.attempt_id=a.id AND s.revision=a.selected_checks_revision AND s.required=1
               AND vc.project_id=t.project_id AND vc.config_revision_id=p.profile_revision_id
               AND vc.enabled=1 AND s.check_id=v.value->>'check_id'))",
        run = crate::checks::effective_run_order()
    );
    let (candidate, facts, clear): (String, String, bool) = db
        .query_row(&sql, [attempt], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .ok_or(Refusal::Plan)?;
    ensure!(clear, Refusal::Hold);
    ensure!(
        crate::checks::trip_checks_passed(db, attempt, &candidate)?,
        Refusal::Checks
    );
    Ok(facts)
}

fn review(db: &Connection, attempt: &str, kind: &str, role: RoleKind) -> Result<(String, String)> {
    let request = gate::latest_relevant(db, attempt, Some(kind))?.ok_or(Refusal::Review)?;
    let (session, generation, revision, identity, facts): (String, String, i64, String, String) = db
        .query_row(
            "SELECT s.id,g.id,g.config_revision,s.capability_identity_json,
               json_array(r.id,r.candidate_hash,r.handoff_hash,r.prompt_hash,r.budget_spent_at,
                 s.id,s.transcript_epoch,g.id,g.authority_generation,g.config_revision,
                 s.capability_key,ap.profile_hash,ap.activation_id,rr.id,rr.consumed_at,rr.metadata_json)
             FROM attempts a JOIN trip_structured_plans p ON p.id=a.structured_plan_id
             JOIN review_requests r ON r.id=?2 AND r.attempt_id=a.id AND r.review_kind=?3
               AND r.candidate_hash=CASE ?3 WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END
               AND (?3!='plan' OR p.review_request_id=r.id)
               AND r.verdict='approved' AND r.delivery_state='finished' AND r.budget_spent_at IS NOT NULL
               AND r.ambiguity_state='none' AND r.replacement_of IS NULL
             JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=a.id AND g.role=?4
               AND g.config_revision=r.settings_revision AND g.status='exited'
             JOIN role_settings rs ON rs.task_id=a.task_id AND rs.role=g.role
               AND rs.effective_generation_id=g.id AND rs.revision=g.config_revision
             JOIN trip_attempt_profiles ap ON ap.attempt_id=a.id AND ap.role=g.role
               AND ap.settings_revision=g.config_revision AND ap.project_config_revision_id=p.profile_revision_id
             JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.provider=g.provider
               AND s.capability_key=ap.capability_key AND s.capability_identity_json IS NOT NULL
               AND s.status='exited' AND json_extract(s.exit_json,'$.process_group_quiescent')=1
             JOIN role_results rr ON rr.session_id=s.id AND rr.role_generation_id=g.id
               AND rr.outcome='approved' AND rr.consumed_at IS NOT NULL
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
               AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
               AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             WHERE a.id=?1
               AND NOT EXISTS(SELECT 1 FROM trip_review_successions WHERE successor=r.id)
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id)
               AND NOT EXISTS(SELECT 1 FROM role_results other WHERE other.id!=rr.id
                 AND other.role_generation_id=g.id
                 AND json_extract(other.metadata_json,'$.review_request_id')=r.id
                 AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=other.id))",
            params![attempt, request, kind, role.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?
        .ok_or(Refusal::Review)?;
    crate::review::require_review_input(db, &request, &session, &generation, revision)
        .context(Refusal::Review)?;
    let bound = crate::trip::attempt_launch_identity(db, attempt, role, revision)
        .context(Refusal::Review)?
        .ok_or(Refusal::Review)?;
    ensure!(
        serde_json::from_str::<Value>(&identity)? == serde_json::to_value(bound)?,
        Refusal::Review
    );
    Ok((request, facts))
}

// An idle Manager may exit before the decision, so the hash omits its process state.
fn handoff(db: &Connection, attempt: &str, final_request: &str) -> Result<(String, String)> {
    let saved = db.query_row(
        "SELECT m.id,json_array(m.id,m.session_id,m.role_generation_id,m.consumed_at,m.metadata_json)
         FROM attempts a JOIN role_settings current ON current.task_id=a.task_id AND current.role='manager'
         JOIN role_generations g ON g.id=current.effective_generation_id
           AND g.attempt_id=a.id AND g.role='manager' AND g.config_revision=current.revision
         JOIN sessions s ON s.id=(SELECT id FROM sessions WHERE role_generation_id=g.id
             ORDER BY created_at DESC,rowid DESC LIMIT 1)
         JOIN role_results m ON m.role_generation_id=g.id AND m.session_id=s.id
           AND m.outcome='handoff_ready' AND m.consumed_at IS NOT NULL
           AND json_extract(m.metadata_json,'$.candidate_hash')=a.candidate_hash
           AND json_extract(m.metadata_json,'$.final_review_request_id')=?2
         WHERE a.id=?1
           AND ((g.status='exited' AND s.status='exited'
                 AND json_extract(s.exit_json,'$.process_group_quiescent')=1)
             OR (g.status='running' AND s.status='running' AND s.provider!='claude'
                 AND s.readiness_state='idle_candidate' AND EXISTS(SELECT 1 FROM role_credentials
                   WHERE role_generation_id=g.id AND revoked_at IS NULL)))
           AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM role_results newer
             WHERE newer.role_generation_id=g.id AND newer.rowid>m.rowid)
           AND NOT EXISTS(SELECT 1 FROM input_leases
             WHERE session_id=s.id AND revoked_at IS NULL AND julianday(expires_at)>julianday('now'))
           AND NOT EXISTS(SELECT 1 FROM role_generations other LEFT JOIN sessions live
               ON live.role_generation_id=other.id
             WHERE other.attempt_id=a.id AND other.id!=g.id
               AND (other.status IN ('launch_reserved','running','stopping','recovery_required')
                 OR live.status IN ('launch_reserved','running','interrupt_requested','recovery_required')))",
        params![attempt, final_request],
        |row| Ok((row.get(0)?, row.get(1)?)),
    );
    Ok(saved.optional()?.ok_or(Refusal::Manager)?)
}
