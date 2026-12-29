pub(crate) mod capacity;
pub(crate) mod checkpoint;
pub(crate) mod evidence;
pub(crate) mod gate;
pub(crate) mod history;
pub(crate) mod integration;
pub(crate) mod materialize;
pub(crate) mod model;
pub(crate) mod notice;
pub(crate) mod service;
pub(crate) mod settlement;
pub(crate) mod successor;
pub(crate) mod tree;
pub(crate) mod verify;
mod version;
pub(crate) mod wire;

use super::operation;
use crate::workspace::reservation;
use anyhow::{ensure, Result};
use model::{Checkpoint, HoldReason, Review, Source};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::collections::BTreeSet;

fn policy_paths(db: &Connection, source: &Source) -> Result<BTreeSet<String>> {
    let (project, files): (String, String) = db.query_row(
        "SELECT t.project_id,(SELECT json_group_array(key) FROM json_each(w.policy_json,'$.files'))
         FROM tasks t JOIN attempts a ON a.task_id=t.id JOIN workspaces w ON w.attempt_id=a.id
         WHERE t.id=?1 AND a.id=?2 AND w.id=?3",
        params![source.task_id, source.attempt_id, source.workspace_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut paths = reservation::guidance(db, &source.task_id, &project)?;
    paths.extend(serde_json::from_str::<Vec<String>>(&files)?);
    Ok(paths)
}

fn requires_plan(db: &Connection, saved: &history::Saved) -> Result<bool> {
    let changes = &saved.comparison().target_changes;
    if changes.is_empty() {
        return Ok(false);
    }
    let guides = policy_paths(db, &saved.point().source)?;
    Ok(tree::changed_paths(changes)
        .any(|path| reservation::policy_input(path) || guides.contains(path)))
}

fn installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='target_operations')",
        [],
        |row| row.get(0),
    )?)
}

fn source_row(db: &Connection, row: &Row<'_>, prior_hold: Option<HoldReason>) -> Result<Source> {
    let review = match (
        row.get::<_, Option<String>>("request_id")?,
        row.get::<_, Option<String>>("verdict")?,
    ) {
        (None, None) => None,
        (Some(request_id), Some(verdict)) => Some(Review {
            request_id,
            verdict: serde_json::from_value(verdict.into())?,
        }),
        _ => anyhow::bail!("The saved candidate review is incomplete."),
    };
    let source = Source {
        task_id: row.get("task_id")?,
        task_version: row.get("task_version")?,
        attempt_id: row.get("attempt_id")?,
        workspace_id: row.get("workspace_id")?,
        workspace_generation: row.get("workspace_generation")?,
        branch: row.get("branch")?,
        branch_generation: row.get("branch_generation")?,
        base: row.get("base_revision")?,
        head: row.get("head")?,
        round_id: row.get("round_id")?,
        snapshot_id: row.get("snapshot_id")?,
        candidate_hash: row.get("candidate_hash")?,
        accepted_snapshot_id: row.get("accepted_snapshot_id")?,
        review,
        cleared: row.get("cleared")?,
        prior_hold,
    };
    source.validate()?;
    let owned: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN tasks t ON t.id=?1
         JOIN projects p ON p.id=t.project_id AND p.repository_identity=w.repository_identity
         WHERE w.id=?2 AND w.attempt_id=?3 AND w.state='ready' AND t.archived_at IS NULL
           AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0)",
        params![source.task_id, source.workspace_id, source.attempt_id],
        |r| r.get(0),
    )?;
    ensure!(owned, "Review the current task workspace.");
    Ok(source)
}

pub(crate) fn source(
    db: &Connection,
    attempt: &str,
    prior_hold: Option<HoldReason>,
) -> Result<Option<Source>> {
    if !installed(db)? {
        return Ok(None);
    }
    let mut statement = db.prepare("SELECT * FROM target_source_heads WHERE attempt_id=?1")?;
    let mut rows = statement.query([attempt])?;
    rows.next()?
        .map(|row| source_row(db, row, prior_hold))
        .transpose()
}

pub(crate) fn current(db: &Connection, checkpoint: &Checkpoint) -> Result<Option<String>> {
    matching_proposal(db, checkpoint, Purpose::Decision)
}

#[derive(PartialEq)]
enum Purpose {
    Decision,
    History,
}

// Only for reading the original series. The caller still verifies the physical
// registration, workspace generation, branch and sealed files.
pub(super) fn retained_source(db: &Connection, point: &Checkpoint) -> Result<bool> {
    if !installed(db)? {
        return Ok(false);
    }
    let s = &point.source;
    // Keep this cursor open so a link cannot appear between the two reads.
    let mut statement = db.prepare(
        "SELECT active.link_id FROM task_workspace_plans q
         LEFT JOIN target_links active ON active.source_task_id=q.task_id AND active.disposition!='retired'
         WHERE q.task_id=?1 AND q.branch=?2 AND (active.link_id IS NOT NULL OR NOT EXISTS(
             SELECT 1 FROM target_links l JOIN target_proposals p ON p.proposal_id=l.proposal_id
             WHERE l.source_task_id=q.task_id AND l.disposition='retired' AND p.checkpoint_hash=?3))",
    )?;
    let mut rows = statement.query(params![s.task_id, point.target.branch, point.identity()?])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    if row.get::<_, Option<String>>(0)?.is_none()
        && source(db, &s.attempt_id, s.prior_hold.clone())?.as_ref() == Some(s)
    {
        return Ok(true);
    }
    Ok(matching_proposal(db, point, Purpose::History)?.is_some())
}

// Select the latest comparison before matching content. A failed or interrupted
// refresh must never revive an older approval, even for the same pair of commits.
fn matching_proposal(
    db: &Connection,
    checkpoint: &Checkpoint,
    purpose: Purpose,
) -> Result<Option<String>> {
    if !installed(db)? {
        return Ok(None);
    }
    let mut statement = db.prepare(
        "SELECT p.*,t.project_id,l.link_id FROM target_bound_sources p JOIN target_latest_comparisons op
           ON op.operation_id=p.proposal_id AND op.state='applied'
         JOIN tasks t ON t.id=p.task_id
         LEFT JOIN target_links l ON l.source_task_id=t.id AND l.disposition!='retired'
         WHERE op.task_id=?1
           AND p.live_version>=p.task_version AND p.checkpoint_hash=?2
           AND (l.link_id IS NULL OR l.proposal_id=p.proposal_id)
           AND (?6 OR l.link_id IS NULL OR (l.disposition='held'
             AND EXISTS(SELECT 1 FROM target_link_versions v JOIN target_operations link
               ON link.operation_id=l.link_id AND link.proposal_id=p.proposal_id
               AND link.state='applied' AND link.action='link' AND link.task_id=t.id
               AND link.attempt_id=p.attempt_id
               WHERE v.link_id=l.link_id AND v.unused)))
           AND p.target_branch=?3 AND p.target_oid=?4 AND p.combined_tree IS ?5",
    )?;
    let mut rows = statement.query(params![
        checkpoint.source.task_id,
        checkpoint.identity()?,
        checkpoint.target.branch,
        checkpoint.target.local,
        checkpoint.combined_tree,
        purpose == Purpose::History,
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let id: String = row.get("proposal_id")?;
    let hold = row
        .get::<_, Option<String>>("prior_hold")?
        .map(|code| serde_json::from_value(code.into()))
        .transpose()?;
    ensure!(
        operation(&id) && source_row(db, row, hold)? == checkpoint.source,
        "The saved target comparison does not match this candidate."
    );
    let project: String = row.get("project_id")?;
    let valid = grant_chain(
        db,
        &id,
        &project,
        &checkpoint.source,
        row.get("live_version")?,
    )?;
    if valid && purpose == Purpose::History && row.get::<_, Option<String>>("link_id")?.is_some() {
        let retained = retained_link(
            db,
            &id,
            &project,
            &checkpoint.source,
            &checkpoint.target.branch,
            &checkpoint.target.local,
            None,
        )?;
        return Ok(retained.then_some(id));
    }
    Ok(valid.then_some(id))
}

fn applied_request(
    row: &Row<'_>,
    proposal: &str,
    project: &str,
    source: &Source,
    version: i64,
) -> Result<Option<wire::Command>> {
    let Some(result) = row.get::<_, Option<String>>("result_json")? else {
        return Ok(None);
    };
    let receipt = wire::Receipt::read(&result)?;
    let request = receipt.request;
    let valid = receipt.state == OperationState::Applied
        && request.operation_id == row.get::<_, String>("operation_id")?
        && request.target.project_id == project
        && request.target.task_id == source.task_id
        && request.target.attempt_id.as_ref() == Some(&source.attempt_id)
        && request.target.task_version == version
        && request.proposal_id.as_deref() == Some(proposal)
        && request.request_hash()? == row.get::<_, String>("request_hash")?;
    Ok(valid.then_some(request))
}

fn retained_link(
    db: &Connection,
    proposal: &str,
    project: &str,
    s: &Source,
    branch: &str,
    target: &str,
    grant: Option<&wire::Command>,
) -> Result<bool> {
    let mut statement = db.prepare(
        "SELECT o.operation_id,o.task_version,o.request_hash,o.result_json,l.disposition,
                l.consumed_attempt_id,t.lifecycle,t.version-v.approved_version AS advances,
                a.id AS child_attempt,t.id AS child_task,a.status AS child_status
         FROM target_links l JOIN target_operations o ON o.operation_id=l.link_id
           AND o.task_id=l.source_task_id AND o.attempt_id=?3 AND o.proposal_id=l.proposal_id
           AND o.action='link' AND o.state='applied'
         JOIN target_operations c ON c.operation_id=l.proposal_id AND c.sequence<o.sequence
         JOIN parked_claims pc ON pc.task_id=l.source_task_id AND pc.attempt_id=?3 AND pc.generation=?4
         JOIN tasks t ON t.id=l.successor_task_id AND t.project_id=?5 AND t.archived_at IS NULL
         JOIN target_link_versions v ON v.link_id=l.link_id
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.branch=?6 AND q.reviewed_base=?7
         LEFT JOIN attempts a ON a.task_id=t.id
         LEFT JOIN target_links parent ON parent.successor_task_id=l.source_task_id
         WHERE l.proposal_id=?1 AND l.source_task_id=?2 AND l.disposition!='retired'
           AND l.root_task_id=coalesce(parent.root_task_id,l.source_task_id)
           AND (parent.link_id IS NULL OR parent.disposition='consumed')
           AND o.task_version=c.task_version+(SELECT count(*) FROM target_grants g
               JOIN target_operations prior ON prior.operation_id=g.operation_id
               WHERE g.proposal_id=l.proposal_id AND prior.sequence<o.sequence)
           AND (q.reserved_base IS NULL OR q.reserved_base=?7)
           AND (a.id IS NULL OR (a.status IN ('workspace_reserved','needs_recovery') AND a.parent_attempt_id IS NULL
               AND a.setup_operation_id IS NULL
               AND a.base_revision=?7 AND q.reserved_base=?7
               AND NOT EXISTS(SELECT 1 FROM attempts other WHERE other.task_id=t.id AND other.id!=a.id)
               AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings b
                   WHERE b.attempt_id=a.id AND b.family='single_agent')
               AND NOT EXISTS(SELECT 1 FROM role_generations g WHERE g.attempt_id=a.id)))",
    )?;
    let mut rows = statement.query(params![
        proposal,
        s.task_id,
        s.attempt_id,
        s.branch_generation,
        project,
        branch,
        target,
    ])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let lifecycle: String = row.get("lifecycle")?;
    if !checkpoint::retained_read(db, grant, proposal, project, s, &lifecycle)? {
        return Ok(false);
    }
    let attempt: Option<String> = row.get("child_attempt")?;
    let disposition: String = row.get("disposition")?;
    let consumed: Option<String> = row.get("consumed_attempt_id")?;
    if !version::transfer_stage(
        &disposition,
        &lifecycle,
        row.get("advances")?,
        row.get::<_, Option<String>>("child_status")?.as_deref(),
        attempt.as_deref(),
        consumed.as_deref(),
    ) {
        return Ok(false);
    }
    let version = row.get("task_version")?;
    let Some(request) = applied_request(row, proposal, project, s, version)? else {
        return Ok(false);
    };
    let wire::Decision::Link {
        revisions,
        quote_version,
        ..
    } = request.decision
    else {
        return Ok(false);
    };
    if quote_version != Some(version) || !reviewed_series(db, s, &revisions)? {
        return Ok(false);
    }
    if lifecycle != "in_progress" {
        return Ok(true);
    }
    reserved_child(
        db,
        &row.get::<_, String>("child_task")?,
        project,
        attempt.as_deref(),
        target,
    )
}

// At reservation the plan is pinned and the attempt exists. The workspace
// and claim are registered only after seeding succeeds.
fn reservation_receipts(db: &Connection, proposal: &str, attempt: &str) -> Result<bool> {
    let mut statement = db.prepare(
        "SELECT p.*,t.project_id FROM target_bound_sources p
         JOIN target_latest_comparisons c ON c.operation_id=p.proposal_id AND c.state='applied'
         JOIN tasks t ON t.id=p.task_id
         JOIN target_links l ON l.proposal_id=p.proposal_id AND l.disposition='held'
         JOIN attempts a ON a.task_id=l.successor_task_id AND a.id=?2
         WHERE p.proposal_id=?1",
    )?;
    let mut rows = statement.query(params![proposal, attempt])?;
    let Some(row) = rows.next()? else {
        return Ok(false);
    };
    let hold = row
        .get::<_, Option<String>>("prior_hold")?
        .map(|code| serde_json::from_value(code.into()))
        .transpose()?;
    let source = source_row(db, row, hold)?;
    let project: String = row.get("project_id")?;
    if !grant_chain(db, proposal, &project, &source, row.get("live_version")?)? {
        return Ok(false);
    }
    retained_link(
        db,
        proposal,
        &project,
        &source,
        &row.get::<_, String>("target_branch")?,
        &row.get::<_, String>("target_oid")?,
        None,
    )
}

fn reserved_child(
    db: &Connection,
    child: &str,
    project: &str,
    attempt: Option<&str>,
    target: &str,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
           AND c.task_id=?1 AND c.repository_identity=w.repository_identity
           AND c.separate_workspace IS NULL AND c.parked_generation IS NULL
         JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN task_branch_owners b ON b.workspace_id=w.id AND b.attempt_id=w.attempt_id
           AND b.task_id=?1 AND b.branch=?2 AND b.head=?3 AND b.state IN ('reserved','owned')
           AND b.parent IS NULL AND length(b.generation)>0
         JOIN projects p ON p.id=?4 AND p.repository_identity=w.repository_identity
         WHERE w.attempt_id=?5 AND w.base_revision=?3 AND w.worktree_head=?3
           AND ((a.status='workspace_reserved' AND w.state='reserved' AND c.state='reserved')
             OR (a.status='needs_recovery' AND t.attention='needs_recovery'
               AND w.state='recovery_required' AND c.state='unknown'
               AND EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id
                 AND r.state='attention_required'
                 AND json_extract(r.detail_json,'$.kind')='workspace_reservation'
                 AND json_extract(r.detail_json,'$.workspace_id')=w.id
                 AND json_extract(r.detail_json,'$.claim_id')=c.id
                 AND json_extract(r.detail_json,'$.base_revision')=w.base_revision)))
           AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0)",
        params![
            child,
            crate::workspace::branch::task_name(child),
            target,
            project,
            attempt,
        ],
        |r| r.get(0),
    )?)
}

fn reviewed_series(db: &Connection, source: &Source, revisions: &[String]) -> Result<bool> {
    let mut statement = db.prepare(
        "WITH RECURSIVE lineage(id) AS (SELECT ?1 UNION SELECT o.parent FROM task_branch_owners o
           JOIN lineage l ON l.id=o.attempt_id WHERE o.task_id=?2 AND o.parent IS NOT NULL)
         SELECT parent,commit_oid FROM local_review_rounds
         WHERE attempt_id IN lineage AND changed=1 ORDER BY rowid LIMIT 65",
    )?;
    let mut rows = statement.query(params![source.attempt_id, source.task_id])?;
    let mut parent = &source.base;
    for commit in revisions {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get::<_, String>(0)? != *parent || row.get::<_, String>(1)? != *commit {
            return Ok(false);
        }
        parent = commit;
    }
    Ok(rows.next()?.is_none() && parent == &source.head)
}

// Count only exact applied receipts in admission order. Filtering invalid rows
// out of this walk could let a duplicate or retired grant hide a version gap.
fn grant_chain(
    db: &Connection,
    proposal: &str,
    project: &str,
    source: &Source,
    live: i64,
) -> Result<bool> {
    let mut query = db.prepare(
        "SELECT g.*,o.request_hash,o.result_json,o.action,
            (o.state='applied' AND o.task_id=?2 AND o.attempt_id=?3
             AND o.proposal_id=g.proposal_id AND o.task_version=g.quote_version
             AND o.sequence>c.sequence AND g.link_id IS l.link_id
             AND g.consumed_attempt_id IS l.consumed_attempt_id
             AND g.disposition=CASE WHEN l.link_id IS NULL THEN 'proposed'
                 WHEN l.disposition='consumed' THEN 'consumed' ELSE 'linked' END) valid
         FROM target_grants g LEFT JOIN target_operations o ON o.operation_id=g.operation_id
         LEFT JOIN target_operations c ON c.operation_id=g.proposal_id
         LEFT JOIN target_links l ON l.source_task_id=?2 AND l.disposition!='retired'
         WHERE g.proposal_id=?1 ORDER BY o.sequence",
    )?;
    let mut rows = query.query(params![proposal, source.task_id, source.attempt_id])?;
    let mut version = source.task_version;
    while let Some(row) = rows.next()? {
        if version >= live
            || !row.get::<_, bool>("valid")?
            || row.get::<_, i64>("quote_version")? != version
        {
            return Ok(false);
        }
        let Some(request) = applied_request(row, proposal, project, source, version)? else {
            return Ok(false);
        };
        let rounds = model::Rounds {
            plan: row.get("plan")?,
            code: row.get("code")?,
            final_review: row.get("final_review")?,
        };
        let limit: Option<i64> = row.get("delivery_cap")?;
        let matches = match &request.decision {
            wire::Decision::Grant {
                quote_version,
                rounds: add,
            } => {
                *quote_version == version
                    && *add == rounds
                    && limit.is_none()
                    && row.get::<_, String>("action")? == "grant"
            }
            wire::Decision::SetLimit {
                quote_version,
                delivery_cap,
            } => {
                *quote_version == version
                    && Some(*delivery_cap) == limit
                    && rounds == model::Rounds::default()
                    && row.get::<_, String>("action")? == "set_limit"
            }
            _ => false,
        };
        if !matches {
            return Ok(false);
        }
        version += 1;
    }
    Ok(version == live)
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OperationState {
    Pending,
    Applied,
    Refused,
    Stopped,
    Interrupted,
    Uncertain,
}

pub(crate) fn operation_state(
    db: &Connection,
    id: &str,
    request_hash: &str,
) -> Result<Option<OperationState>> {
    ensure!(
        operation(id) && model::hash(request_hash),
        "Invalid target operation."
    );
    if !installed(db)? {
        return Ok(None);
    }
    let stored: Option<(String, String)> = db
        .query_row(
            "SELECT request_hash,state FROM target_operations WHERE operation_id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((hash, state)) = stored else {
        return Ok(None);
    };
    ensure!(hash == request_hash, "This operation has different inputs.");
    Ok(Some(serde_json::from_value(state.into())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Scratch;
    use crate::store::{Store, APPLICATION_ID, CURRENT_SCHEMA_VERSION};
    use model::{Method, Observation, Remote, Target, Verdict};
    use uuid::Uuid;

    pub(super) fn checkpoint() -> Checkpoint {
        Checkpoint {
            source: Source {
                task_id: "task".into(),
                task_version: 1,
                attempt_id: "attempt".into(),
                workspace_id: "workspace".into(),
                workspace_generation: "a".repeat(64),
                branch: crate::workspace::branch::task_name("task"),
                branch_generation: "generation".into(),
                base: "1".repeat(40),
                head: "2".repeat(40),
                round_id: "freeze".into(),
                snapshot_id: "snapshot".into(),
                candidate_hash: "b".repeat(64),
                accepted_snapshot_id: None,
                review: Some(Review {
                    request_id: "request".into(),
                    verdict: Verdict::RequestChanges,
                }),
                cleared: true,
                prior_hold: Some(HoldReason::NeedsInput),
            },
            target: Target {
                registration: "c".repeat(64),
                branch: "main".into(),
                local: "3".repeat(40),
                remote: None,
            },
            method: Method::Squash,
            git_hash: "d".repeat(64),
            selected_input_hash: None,
            configuration_hash: "e".repeat(64),
            checks: vec![],
            combined_tree: Some("4".repeat(40)),
        }
    }

    #[test]
    fn checkpoint_binds_movement_and_cleared_review() -> Result<()> {
        let mut point = checkpoint();
        let original = point.identity()?;
        point.target.local = "5".repeat(40);
        assert_ne!(original, point.identity()?);
        point.target.local = "3".repeat(40);
        assert_eq!(original, point.identity()?);
        point.target.remote = Some(Remote {
            repository: "owner/project".into(),
            target: Observation::Unknown,
            head: Observation::Absent,
        });
        let unknown = point.identity()?;
        assert_ne!(unknown, original);
        point.target.remote.as_mut().unwrap().target = Observation::Absent;
        assert_ne!(unknown, point.identity()?);
        point.source.review.as_mut().unwrap().verdict = Verdict::Approved;
        assert!(point.identity().is_err());
        point.source.review = None;
        assert!(point.identity().is_err());
        Ok(())
    }

    #[test]
    fn checkpoint_uses_registered_branch_rules_and_typed_hold() -> Result<()> {
        let mut point = checkpoint();
        point.target.branch = "release/日本語".into();
        let saved = serde_json::to_value(&point)?;
        let restored: Checkpoint = serde_json::from_value(saved.clone())?;
        assert_eq!(restored.identity()?, point.identity()?);
        assert_eq!(saved["source"]["review"]["verdict"], "request_changes");
        let mut invalid = saved;
        invalid["source"]["prior_hold"] = "private/path".into();
        assert!(serde_json::from_value::<Checkpoint>(invalid).is_err());
        for name in [
            "refs/heads/main",
            "agentpane/task-x",
            "MeRgE_HeAd",
            &"a".repeat(40),
        ] {
            point.target.branch = name.to_owned();
            assert!(point.identity().is_err());
        }
        Ok(())
    }

    #[test]
    fn retained_history_stops_after_the_first_reservation() {
        use version::transfer_stage;

        let child = Some("child");
        let reserved = Some("workspace_reserved");
        let recovery = Some("needs_recovery");
        assert!(transfer_stage("held", "backlog", 0, None, None, None));
        assert!(transfer_stage("held", "ready", 0, None, None, None));
        assert!(transfer_stage("held", "ready", 0, reserved, child, None));
        assert!(!transfer_stage("held", "backlog", 0, reserved, child, None));
        assert!(!transfer_stage("retired", "backlog", 0, None, None, None));
        let consumed =
            |stage, delta, status, id| transfer_stage("consumed", stage, delta, status, child, id);
        assert!(consumed("ready", 0, reserved, child));
        assert!(consumed("in_progress", 1, reserved, child));
        assert!(consumed("in_progress", 2, recovery, child));
        assert!(!consumed("in_progress", 1, reserved, Some("later")));
        assert!(!consumed("in_progress", 2, reserved, child));
        assert!(!consumed("in_progress", 1, recovery, child));
        assert!(!consumed("in_progress", 1, reserved, None));
    }

    #[test]
    fn recovery_requires_the_same_reserved_child_and_claim() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../migrations/001_initial.sql"))?;
        db.execute_batch(
            r#"INSERT INTO projects(id,display_name,repository_path,repository_identity,base_revision,created_at,updated_at)
               VALUES('p','Project','/project','repo','base','t','t');
               INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
               VALUES('child','p','Replacement','in_progress','t','t');
               INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,status,created_at,updated_at)
               VALUES('a','child','ctx','planning','base',1,'workspace_reserved','t','t');
               INSERT INTO workspaces VALUES('w','a','repo','/copy','base','base',
                 '{"workspace_mode":"isolated_worktree","workspace_ownership":"owned_worktree"}','reserved','t','t');
               INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
               VALUES('claim','child','a','repo','reserved','t','t');"#,
        )?;
        db.execute(
            "INSERT INTO task_branch_owners VALUES('a','child','w',NULL,?1,'base','generation','owned')",
            [crate::workspace::branch::task_name("child")],
        )?;
        let valid = || reserved_child(&db, "child", "p", Some("a"), "base");
        assert!(valid()?);
        assert!(!reserved_child(&db, "child", "p", Some("a"), "moved")?);
        db.execute_batch(
            "UPDATE tasks SET attention='needs_recovery';
             UPDATE attempts SET status='needs_recovery';
             UPDATE claims SET state='unknown';
             UPDATE workspaces SET state='recovery_required';",
        )?;
        assert!(!valid()?);
        db.execute_batch(
            r#"INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
               VALUES('recovery','a','attention_required',
                 '{"kind":"workspace_reservation","workspace_id":"w","claim_id":"claim","base_revision":"base"}','t','t');"#,
        )?;
        assert!(valid()?);
        db.execute(
            "UPDATE recovery_records SET detail_json=json_set(detail_json,'$.claim_id','other')",
            [],
        )?;
        assert!(!valid()?);
        Ok(())
    }

    #[test]
    fn retained_link_receipt_binds_the_original_decision() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let proposal = Uuid::new_v4().to_string();
        let id = Uuid::new_v4().to_string();
        let s = checkpoint().source;
        let body = serde_json::json!({
            "kind":"target_review","operation_id":id,"proposal_id":proposal,
            "authorization":"a".repeat(64),
            "target":{"project_id":"p","task_id":"task","attempt_id":"attempt","task_version":1},
            "decision":{"action":"link","changed_scope":true,"replay":"repair",
                "revisions":[s.head],"quote_version":1}
        });
        let hash = wire::command(wire::COMMAND, &body)?.request_hash()?;
        let mut receipt = serde_json::json!({"request":body,"state":"applied","reason":null});
        let matches = |receipt: &serde_json::Value| -> Result<bool> {
            let mut stmt =
                db.prepare("SELECT ?1 AS operation_id,?2 AS request_hash,?3 AS result_json")?;
            let mut rows = stmt.query(params![id, hash, receipt.to_string()])?;
            Ok(applied_request(rows.next()?.unwrap(), &proposal, "p", &s, 1)?.is_some())
        };
        assert!(matches(&receipt)?);
        receipt["request"]["decision"]["changed_scope"] = false.into();
        assert!(!matches(&receipt)?);
        receipt["request"]["decision"]["changed_scope"] = true.into();
        receipt["state"] = "pending".into();
        assert!(!matches(&receipt)?);
        Ok(())
    }

    #[test]
    fn grant_versions_require_exact_applied_receipts() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../migrations/001_initial.sql"))?;
        db.execute_batch(include_str!("../workflow/progression.sql"))?;
        // Only exercise the grant walk. The uncommitted rows have no physical workspace.
        let tx = db.unchecked_transaction()?;
        tx.pragma_update(None, "defer_foreign_keys", true)?;
        let proposal = Uuid::new_v4().to_string();
        let id = Uuid::new_v4().to_string();
        let source = checkpoint().source;
        let request = wire::command(
            wire::COMMAND,
            &serde_json::json!({
                "kind":"target_review","operation_id":id,"proposal_id":proposal,
                "authorization":"a".repeat(64),
                "target":{"project_id":"p","task_id":"task","attempt_id":"attempt","task_version":1},
                "decision":{"action":"grant","quote_version":1,
                    "rounds":{"plan":0,"code":1,"final_review":0}}
            }),
        )?;
        let receipt = wire::Receipt {
            request,
            state: OperationState::Applied,
            reason: None,
        };
        tx.execute(
            "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                action,request_hash,state,created_at)
             VALUES(?1,'task','attempt',1,'compare',?2,'applied','t')",
            params![proposal, "b".repeat(64)],
        )?;
        tx.execute(
            "INSERT INTO target_proposals(proposal_id,task_id,attempt_id,task_version,
                checkpoint_hash,workspace_id,workspace_generation,branch,branch_generation,
                base_revision,head,round_id,snapshot_id,candidate_hash,cleared,target_branch,target_oid)
             VALUES(?1,'task','attempt',1,?2,'workspace',?2,'branch','generation',
                'base','head','freeze','snapshot',?2,0,'main',?3)",
            params![proposal, "b".repeat(64), "3".repeat(40)],
        )?;
        tx.execute(
            "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                action,proposal_id,request_hash,state,created_at)
             VALUES(?1,'task','attempt',1,'grant',?2,?3,'pending','t')",
            params![id, proposal, receipt.request.request_hash()?],
        )?;
        tx.execute(
            "INSERT INTO target_grants(operation_id,proposal_id,quote_version,code,disposition)
             VALUES(?1,?2,1,1,'proposed')",
            params![id, proposal],
        )?;
        let current = |version| grant_chain(&tx, &proposal, "p", &source, version);
        assert!(!current(2)?);
        tx.execute(
            "UPDATE target_operations SET state='applied',result_json=?1 WHERE operation_id=?2",
            params![serde_json::to_string(&receipt)?, id],
        )?;
        assert!(current(2)?);
        assert!(!current(1)?);
        assert!(!current(3)?);
        tx.execute("UPDATE target_grants SET disposition='retired'", [])?;
        assert!(!current(2)?);
        Ok(())
    }

    #[test]
    fn legacy_open_preserves_latest_comparison_after_interruption() -> Result<()> {
        let root = std::env::temp_dir().join(format!("target-{}", Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let temp = Scratch(root.canonicalize()?);
        let path = temp.0.join("state.db");
        {
            let db = Connection::open(&path)?;
            db.execute_batch(include_str!("../../migrations/001_initial.sql"))?;
            db.pragma_update(None, "application_id", APPLICATION_ID)?;
            db.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        }
        {
            let reader = Store::open_current_readonly(&path)?;
            let db = reader.lock()?;
            assert!(source(&db, "attempt", None)?.is_none());
            assert!(!installed(&db)?);
        }
        let latest = Uuid::new_v4().to_string();
        let hash = "a".repeat(64);
        {
            let store = Store::open(&path)?;
            let db = store.lock()?;
            db.execute_batch(
                "INSERT INTO projects(id,display_name,repository_path,repository_identity,
                    base_revision,created_at,updated_at) VALUES('p','p','/p','repo','base','t','t');
                 INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
                    VALUES('task','p','task','in_progress','t','t');
                 INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
                    status,created_at,updated_at) VALUES('attempt','task','ctx','needs_input',
                    'base',1,'held','t','t');",
            )?;
            for (id, state) in [
                (Uuid::new_v4().to_string(), "applied"),
                (latest.clone(), "interrupted"),
            ] {
                db.execute(
                    "INSERT INTO target_operations(operation_id,task_id,attempt_id,task_version,
                        action,request_hash,state,created_at)
                     VALUES(?1,'task','attempt',1,'compare',?2,?3,'t')",
                    params![id, hash, state],
                )?;
            }
        }
        let store = Store::open(&path)?;
        let db = store.lock()?;
        assert_eq!(
            db.query_row("SELECT count(*) FROM target_materializations", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        let id: String = db.query_row(
            "SELECT operation_id FROM target_latest_comparisons WHERE task_id='task'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(id, latest);
        assert_eq!(
            operation_state(&db, &id, &hash)?,
            Some(OperationState::Interrupted)
        );
        assert!(operation_state(&db, &id, &"b".repeat(64)).is_err());
        assert!(source(&db, "attempt", None)?.is_none());
        Ok(())
    }
}
