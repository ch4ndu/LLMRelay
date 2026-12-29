//! Evidence for one unanswered paid delivery. Only a verified recovery can
//! account for an interrupted capture or an unresolved invocation state.
use super::{checkpoint, history, wire::Scope};
use crate::{store::json_hash, workflow::end};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

const REVIEW: &str = "Check the parked review and its recovery before continuing.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Turn {
    pub(super) session: String,
    pub(super) generation: String,
    pub(super) epoch: String,
    pub(super) invocation: Option<String>,
    pub(super) prior: Option<String>,
    pub(super) recovered: bool,
    pub(super) coordinated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) retirement: Option<String>,
    pub(super) physical: String,
}

impl Turn {
    pub(crate) fn accounts_for(
        &self,
        session: &str,
        generation: Option<&str>,
        epoch: Option<&str>,
        previous: bool,
    ) -> bool {
        let expected = if previous {
            self.prior.as_deref()
        } else {
            Some(self.epoch.as_str())
        };
        self.recovered
            && self.session == session
            && generation == Some(self.generation.as_str())
            && expected.is_some()
            && expected == epoch
    }

    pub(super) fn matches(mut self, db: &Connection, request: &str, saved: &Turn) -> Result<bool> {
        use history::settlement::Resume;
        self.physical.clone_from(&saved.physical);
        if &self != saved {
            return Ok(false);
        }
        match history::settlement::resume(db, request, &self)? {
            Some(Resume::Original) => Ok(self.bind(db, request)? && &self == saved),
            Some(Resume::Pending {
                request: next,
                refused,
                predecessor,
            }) => Ok(
                self.bind_input(db, request, &next, &refused, predecessor.as_deref())?
                    && &self == saved,
            ),
            Some(Resume::Advanced) => Ok(true),
            None => Ok(false),
        }
    }

    pub(super) fn bind(&mut self, db: &Connection, request: &str) -> Result<bool> {
        self.bind_input(db, request, request, &[], None)
    }

    fn bind_input(
        &mut self,
        db: &Connection,
        request: &str,
        input: &str,
        refused: &[crate::domain::ObservedProcessIdentity],
        predecessor: Option<&history::settlement::Predecessor>,
    ) -> Result<bool> {
        // Reservation moves the exit to the invocation. Refusal restores that
        // exit but retains the successor's input and ordinal. Only the verified
        // failed wrappers are absent from the original digest and recovery count.
        let row = db.query_row(
            "WITH predecessor AS (
               SELECT x.id,x.role_generation_id,x.status,x.launch_state,x.resume_count,x.native_session_id,
                  json_extract(?11,'$.invocation') AS pending,
                  CASE WHEN ?11 IS NULL THEN x.capture_state ELSE json_extract(?11,'$.capture.state') END AS capture_state,
                  CASE WHEN ?11 IS NULL THEN x.process_identity_json ELSE json_extract(?11,'$.capture.process') END AS process_identity_json,
                  CASE WHEN ?11 IS NULL THEN x.recovery_root_pid ELSE json_extract(?11,'$.root') END AS recovery_root_pid,
                  CASE WHEN ?11 IS NULL THEN x.recovery_process_group_id ELSE json_extract(?11,'$.group') END AS recovery_process_group_id,
                  CASE WHEN ?11 IS NULL THEN x.recovery_anchor_json ELSE json_extract(?11,'$.anchor') END AS recovery_anchor_json,
                  CASE WHEN ?11 IS NULL THEN x.exit_json ELSE json_extract(?11,'$.capture.exit') END AS exit_json,
                  CASE WHEN ?11 IS NULL THEN x.launch_boot_identity ELSE json_extract(?11,'$.boot') END AS launch_boot_identity
               FROM sessions x
               WHERE x.id=?2 AND x.desired_running=0 AND x.capture_error IS NULL
                 AND ((x.status='exited' AND x.transcript_epoch=?4 AND ?11 IS NULL)
                   OR (x.status='launch_reserved' AND ?11 IS NOT NULL AND x.exit_json IS NULL))),
             prior_processes AS (
               SELECT pid,native_start_marker,process_group_id,parent_pid FROM session_processes WHERE session_id=?2
               EXCEPT
               SELECT json_extract(value,'$.pid'),json_extract(value,'$.native_start_marker'),
                      json_extract(value,'$.process_group_id'),json_extract(value,'$.parent_pid') FROM json_each(?10))
             SELECT r.settings_revision,json_array(
                CASE WHEN NOT ?9 THEN s.launch_state WHEN NOT ?7 THEN 'finished'
                  WHEN EXISTS(SELECT 1 FROM recovery_records h WHERE h.session_id=s.id
                    AND h.state='resolved_quiescent' AND h.created_at BETWEEN r.budget_spent_at AND r.updated_at
                    AND json_type(h.detail_json,'$.kind') IS NULL) THEN 'started' ELSE 'delivery_unknown' END,
                s.capture_state,s.process_identity_json,
                s.recovery_root_pid,s.recovery_process_group_id,s.launch_boot_identity,s.recovery_anchor_json,
                s.exit_json,coalesce(i.resume_ordinal,0),s.native_session_id,i.prior_exit_json,i.prior_launch_boot_identity,
                i.prior_recovery_anchor_json,i.prior_recovery_root_pid,i.prior_recovery_process_group_id,
                (SELECT json_group_array(json_array(pid,native_start_marker,process_group_id))
                   FROM (SELECT * FROM prior_processes ORDER BY pid,native_start_marker))),
                s.launch_boot_identity,
                CASE WHEN ?7 AND json_extract(s.exit_json,'$.verification.verification.source')='operating_system_boot_changed'
                  THEN coalesce(json_extract(s.exit_json,'$.verification.verification.current_boot'),'') END
             FROM review_requests r JOIN predecessor s ON s.id=r.session_id
             JOIN role_generations g ON g.id=s.role_generation_id AND g.status=s.status
             LEFT JOIN resume_invocations i ON i.id=?5 AND i.session_id=s.id
               AND i.transcript_epoch=?4 AND (?9 OR i.resume_ordinal=s.resume_count)
               AND i.prior_transcript_epoch=?6
             WHERE r.id=?1 AND g.id=?3
               AND (?10='[]' OR (SELECT count(*) FROM prior_processes)+json_array_length(?10)=
                    (SELECT count(*) FROM session_processes WHERE session_id=?2))
               AND s.capture_state IN ('complete','capturing')
               AND json_extract(s.exit_json,'$.process_group_quiescent')=1
               AND coalesce(json_extract(s.exit_json,'$.capture_incomplete'),0)=0
               AND coalesce(json_extract(s.exit_json,'$.descendants_remained_after_kill'),0)=0
               AND json_extract(s.exit_json,'$.capture_write_error') IS NULL
               AND ((?5 IS NULL AND (?9 OR s.resume_count=0)) OR (i.id IS NOT NULL
                 AND i.state=CASE WHEN ?7 THEN 'delivery_unknown' ELSE 'exited' END
                 AND (i.process_identity_json=s.process_identity_json OR
                    (NOT ?8 AND i.process_identity_json IS NULL))))
               AND NOT EXISTS(SELECT 1 FROM resume_invocations other WHERE other.session_id=s.id
                 AND other.id IS NOT ?5 AND other.id IS NOT s.pending AND other.state NOT IN ('exited','proven_nondelivery'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE session_id=s.id AND state='attention_required')
               AND ((NOT ?7 AND (s.pending IS NOT NULL OR s.launch_state='finished') AND s.capture_state='complete')
                 OR (?7 AND json_extract(s.exit_json,'$.source')='recorded_process_inventory_reconciled'
                   AND (SELECT count(*) FROM recovery_records h WHERE h.session_id=s.id
                     AND h.attempt_id=r.attempt_id AND h.state='resolved_quiescent'
                     AND ((?8 AND h.created_at=i.updated_at)
                       OR (?8 AND i.id IS NULL AND h.created_at>=r.budget_spent_at)
                       OR (NOT ?8 AND h.resolved_at=r.updated_at))
                     AND h.resolved_at<=r.updated_at
                     AND (h.process_identity_json=s.process_identity_json OR (?5 IS NULL AND h.process_identity_json IS NULL))
                     AND json_extract(h.detail_json,'$.human_annotation')=json_extract(s.exit_json,'$.human_annotation')
                     AND json_extract(h.detail_json,'$.verification')=json_patch('{}',json_extract(s.exit_json,'$.verification'))
                     AND json_extract(h.detail_json,'$.verification.verification.recorded_identities')=
                       (SELECT count(*) FROM prior_processes)
                     AND ((json_extract(h.detail_json,'$.verification.verification.source')='operating_system_boot_changed'
                       AND json_extract(h.detail_json,'$.verification.verification.recorded_boot')=s.launch_boot_identity
                       AND json_extract(h.detail_json,'$.verification.verification.current_boot')!=s.launch_boot_identity)
                       OR (json_extract(h.detail_json,'$.verification.verification.source') IS NOT 'operating_system_boot_changed'
                       AND json_extract(h.detail_json,'$.verification.verification.process_group_id')=s.recovery_process_group_id
                       AND json_extract(h.detail_json,'$.verification.verification.anchor_pid')=s.recovery_root_pid))
                     AND (s.pending IS NOT NULL OR s.launch_state=CASE WHEN ?9 THEN 'finished' WHEN json_type(h.detail_json,'$.kind') IS NULL
                       THEN 'started' ELSE 'delivery_unknown' END))=1))",
            params![request, self.session, self.generation, self.epoch, self.invocation, self.prior,
                self.recovered, self.coordinated || self.retirement.is_some(), input != request,
                serde_json::to_string(refused)?, predecessor.map(serde_json::to_string).transpose()?],
            |row| Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
            )),
        ).optional()?;
        let Some((revision, evidence, boot, reboot)) = row else {
            return Ok(false);
        };
        if let Some(current) = reboot {
            if !boot.as_deref().is_some_and(|prior| {
                crate::supervisor::boot_identity_proves_reboot(prior, &current)
            }) {
                return Ok(false);
            }
        }
        if crate::review::require_review_input(db, input, &self.session, &self.generation, revision)
            .is_err()
        {
            return Ok(false);
        }
        self.physical = json_hash(&evidence)?;
        Ok(true)
    }
}

// This is deliberately independent of successor eligibility. The first
// placement has a pending link and no parked claim yet. Every later reader
// must find both the applied link and the original parked claim.
fn linked(db: &Connection, task: &str, placing: bool) -> Result<Option<Turn>> {
    if !super::installed(db)? || !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_links l JOIN target_proposals p ON p.proposal_id=l.proposal_id
         WHERE l.source_task_id=?1 AND l.disposition!='retired' AND p.request_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings w WHERE w.attempt_id=p.attempt_id
             AND w.family='single_agent'))",
        [task], |row| row.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    let mut stmt = db.prepare(
        "SELECT b.*,t.project_id FROM target_parking_sources b
         JOIN tasks t ON t.id=b.task_id JOIN target_operations o ON o.operation_id=b.link_id
         JOIN target_evidence cmp ON cmp.operation_id=b.proposal_id AND cmp.checkpoint_hash=b.checkpoint_hash
         WHERE b.task_id=?1 AND ((?2 AND o.state='pending' AND b.disposition='held')
           OR (NOT ?2 AND o.state='applied' AND EXISTS(
             SELECT 1 FROM parked_claims pc JOIN target_evidence e ON e.operation_id=b.link_id
               AND e.proposal_id=b.proposal_id AND e.checkpoint_hash=b.checkpoint_hash
               AND e.restore_id IS cmp.restore_id
             WHERE pc.task_id=b.task_id AND pc.attempt_id=b.attempt_id)))",
    )?;
    let mut rows = stmt.query(params![task, placing])?;
    let row = rows.next()?.context(REVIEW)?;
    let scope = Scope {
        project_id: row.get("project_id")?,
        task_id: task.into(),
        attempt_id: Some(row.get("attempt_id")?),
        task_version: row.get("live_version")?,
    };
    let link = row.get_ref("link_id")?.as_str()?;
    let (proposal, saved) = history::latest_comparison(db, &scope)?.context(REVIEW)?;
    let source = &saved.point().source;
    let hold = row
        .get::<_, Option<String>>("prior_hold")?
        .map(|reason| serde_json::from_value(reason.into()))
        .transpose()?;
    ensure!(
        proposal == row.get_ref("proposal_id")?.as_str()?
            && saved.point().identity()? == row.get_ref("checkpoint_hash")?.as_str()?
            && super::source_row(db, row, hold)? == *source
            && super::grant_chain(db, &proposal, &scope.project_id, source, scope.task_version)?,
        REVIEW
    );
    let entry = history::lookup(db, &scope, link)?.context(REVIEW)?;
    let super::wire::Decision::Link {
        revisions,
        quote_version,
        ..
    } = &entry.receipt.request.decision
    else {
        anyhow::bail!(REVIEW);
    };
    ensure!(
        *quote_version == Some(entry.receipt.request.target.task_version)
            && saved
                .comparison()
                .original
                .iter()
                .map(|r| &r.commit)
                .eq(revisions)
            && super::reviewed_series(db, source, revisions)?,
        REVIEW
    );
    if placing {
        ensure!(
            !db.is_autocommit() && entry.progress == Some(history::Progress::Reserved),
            REVIEW
        );
    } else {
        let history::Proof::Replay(steps) = history::evidence(db, &scope, link)? else {
            anyhow::bail!(REVIEW);
        };
        ensure!(
            !steps.is_empty()
                && saved
                    .comparison()
                    .original
                    .iter()
                    .take(steps.len())
                    .eq(steps.iter().map(|step| &step.original)),
            REVIEW
        );
    }
    checkpoint::linked_turn(db, &saved)
}

pub(crate) fn parking_evidence(db: &Connection, task: &str, placing: bool) -> Result<String> {
    let turn = linked(db, task, placing)?;
    end::review_evidence(db, task, turn.as_ref())
}

// Repository checks include other tasks and earlier links in the same
// repository. Shutdown also checks unfinished captures across all projects.
pub(crate) fn require_settled(db: &Connection, repository: Option<&str>) -> Result<()> {
    let mut stmt = db.prepare(
        "WITH unsettled AS (
           SELECT session_id,id FROM resume_invocations WHERE state NOT IN ('exited','proven_nondelivery')
           UNION ALL
           SELECT s.id,NULL FROM sessions s WHERE ?1 IS NULL AND s.status='exited' AND s.capture_state!='complete'
             AND NOT EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=s.id
               AND i.state NOT IN ('exited','proven_nondelivery'))
         )
         SELECT u.session_id,t.id,u.id FROM unsettled u LEFT JOIN sessions s ON s.id=u.session_id
         LEFT JOIN role_generations g ON g.id=s.role_generation_id
         LEFT JOIN attempts a ON a.id=g.attempt_id LEFT JOIN tasks t ON t.id=a.task_id
         LEFT JOIN projects p ON p.id=t.project_id
         WHERE ?1 IS NULL OR p.repository_identity=?1",
    )?;
    let mut rows = stmt.query([repository])?;
    while let Some(row) = rows.next()? {
        let task = row.get::<_, Option<String>>(1)?.context(REVIEW)?;
        let turn = linked(db, &task, false)?.context(REVIEW)?;
        ensure!(
            turn.recovered
                && turn.session == row.get_ref(0)?.as_str()?
                && turn.invocation == row.get::<_, Option<String>>(2)?,
            REVIEW
        );
        end::review_evidence(db, &task, Some(&turn))?;
    }
    Ok(())
}
