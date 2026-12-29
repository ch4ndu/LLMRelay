use super::{oid, Failure};
use crate::{
    delivery::{service::Evidence, target::gate},
    mobile::evidence,
    snapshot::comparison::Request,
    store::json_hash,
    workspace::{branch, cleanup, reservation},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
pub(super) struct Source {
    attempt: String,
    snapshot: String,
    hash: String,
    base: String,
    head: String,
    claim: String,
    identity: String,
    acceptance: String,
    conformance: String,
    reviews: Vec<Value>,
    checks: Vec<(String, String)>,
}

pub(super) fn source(db: &Connection, project: &str, task: &str) -> Result<Source> {
    cleanup::require_live(db, task)?;
    ensure!(reservation::input(db, task)?.is_none(), Failure::Blocked);
    // Normal TRIP handoff only. Exception decisions and Main copies have different proofs.
    let mut saved = db.query_row(
        "SELECT a.id,s.id,s.manifest_hash,a.base_revision,o.head,p.repository_identity,
            a.human_acceptance_at,c.id,cl.id
         FROM tasks t JOIN projects p ON t.project_id=p.id JOIN attempts a ON a.task_id=t.id
         JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
         JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.workspace_id=w.id AND s.attempt_id=a.id
         JOIN task_branch_owners o ON o.task_id=t.id AND o.attempt_id=a.id AND o.workspace_id=w.id
            AND o.state='owned' AND o.branch=?3 AND o.head=s.candidate_head
         JOIN claims cl ON cl.task_id=t.id AND cl.attempt_id=a.id AND cl.state='running'
            AND cl.repository_identity=p.repository_identity AND (cl.separate_workspace IS NULL OR cl.separate_workspace=w.id)
         JOIN trip_conformance_receipts c ON c.attempt_id=a.id AND c.revision=a.manager_conformance_revision
            AND c.candidate_hash=a.candidate_hash
         LEFT JOIN task_workflow_selections sel ON sel.task_id=t.id
         WHERE p.id=?1 AND t.id=?2 AND t.lifecycle='done' AND a.status='done'
           AND a.phase='awaiting_human_review' AND a.human_acceptance_at IS NOT NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND s.kind='accepted' AND s.complete=1 AND s.manifest_hash=a.candidate_hash
           AND s.workspace_hash=s.manifest_hash AND s.original_base=a.base_revision
           AND w.base_revision=a.base_revision AND w.path!=p.repository_path
           AND s.snapshot_base=s.candidate_head AND w.state='ready'
           AND length(CAST(s.manifest_json AS BLOB))<=262144
           AND json_extract(s.manifest_json,'$.total_bytes') BETWEEN 0 AND 4194304
           AND json_array_length(s.manifest_json,'$.entries') BETWEEN 1 AND 256
           AND json_extract(s.manifest_json,'$.candidate_head')=s.candidate_head
           AND COALESCE(sel.family,'trip')='trip'
           AND COALESCE(sel.workspace_mode,'isolated_worktree')='isolated_worktree'
           AND COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree'
           AND json_extract(w.policy_json,'$.baseline_snapshot_id') IS NULL
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=a.id AND family!='trip')
           AND NOT EXISTS(SELECT 1 FROM trip_progression_decisions WHERE attempt_id=a.id AND action IN ('accept','waive'))
           AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=a.id AND required=1 AND state!='yielded')
           AND NOT EXISTS(SELECT 1 FROM occupied_claims WHERE repository_identity=p.repository_identity AND id!=cl.id)
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE (attempt_id=a.id OR id='database-restore-hold')
                AND state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id
                AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
           AND NOT EXISTS(SELECT 1 FROM sessions x JOIN role_generations g ON g.id=x.role_generation_id
                WHERE g.attempt_id=a.id AND (x.status NOT IN ('exited','launch_failed')
                  OR (x.process_identity_json IS NOT NULL AND json_extract(x.exit_json,'$.process_group_quiescent') IS NOT 1)
                  OR EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=x.id
                      AND i.state NOT IN ('exited','proven_nondelivery'))))",
        params![project,task,branch::task_name(task)], |r| Ok(Source {
            attempt:r.get(0)?, snapshot:r.get(1)?, hash:r.get(2)?, base:r.get(3)?,
            head:r.get(4)?, claim:r.get(8)?, identity:r.get(5)?, acceptance:r.get(6)?, conformance:r.get(7)?,
            reviews:vec![], checks:vec![],
        })
    ).context(Failure::Blocked)?;
    ensure!(
        oid(&saved.base)
            && oid(&saved.head)
            && uuid::Uuid::parse_str(&saved.snapshot)?.to_string() == saved.snapshot,
        Failure::Blocked
    );
    if crate::workflow::progression::installed(db)? {
        let (pending, compared): (bool, bool) = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_operations WHERE task_id=?1
               AND state IN ('pending','uncertain')),
             EXISTS(SELECT 1 FROM target_latest_comparisons WHERE task_id=?1 AND attempt_id=?2)",
            params![task, saved.attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            crate::workflow::progression::can_spend(db, &saved.attempt)?
                && !pending
                && (!compared
                    || gate::poll(db, &saved.attempt, gate::Step::FreshWork)
                        == gate::Status::Ordinary),
            Failure::Blocked
        );
    }
    saved.checks = evidence::required_checks(db, &saved.attempt, task, &saved.hash)?;
    let mut history=db.prepare(
        "SELECT r.id,r.review_kind,r.verdict,r.candidate_hash,r.delivery_state,
         (SELECT MIN(rr.id) FROM role_results rr JOIN role_generations g ON g.id=rr.role_generation_id
           JOIN sessions x ON x.id=rr.session_id AND x.role_generation_id=g.id
           WHERE g.attempt_id=r.attempt_id AND g.role='final_verifier' AND x.validation_cell IS NULL
             AND g.id=r.role_generation_id AND x.id=r.session_id AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
             AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions u WHERE u.role_result_id=rr.id)
           HAVING COUNT(*)=1)
         FROM review_requests r WHERE r.attempt_id=?1 ORDER BY r.rowid LIMIT 65")?;
    let mut rows = history.query([&saved.attempt])?;
    while let Some(row) = rows.next()? {
        saved.reviews.push(
            json!({"id":row.get::<_,String>(0)?,"kind":row.get::<_,String>(1)?,
            "verdict":row.get::<_,Option<String>>(2)?,"candidate":row.get::<_,String>(3)?,
            "state":row.get::<_,String>(4)?,"result":row.get::<_,Option<String>>(5)?}),
        );
    }
    let last = saved.reviews.last().context(Failure::Blocked)?;
    ensure!(
        saved.reviews.len() <= 64
            && last["kind"] == "final"
            && last["state"] == "finished"
            && last["candidate"] == saved.hash
            && last["verdict"] == "approved"
            && last["result"].is_string(),
        Failure::Blocked
    );
    Ok(saved)
}

impl Source {
    pub fn target(&self, project: &str, task: &str) -> Request {
        Request {
            project_id: Some(project.into()),
            task_id: task.into(),
            attempt_id: self.attempt.clone(),
            snapshot_id: self.snapshot.clone(),
            candidate_hash: self.hash.clone(),
            index: None,
        }
    }

    pub fn evidence(self) -> Result<Evidence> {
        Ok(Evidence {
            key: json_hash(&self)?,
            checks: self.checks.into_iter().map(|(_, name)| name).collect(),
        })
    }
}
