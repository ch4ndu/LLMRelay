//! Read-only desktop comparisons. The saved inventory supplies every path,
//! including deletions. Never recapture the live worktree for display.
use super::{SnapshotEntry, SnapshotManifest};
use crate::ledger::{LessonFile, LessonTarget};
use crate::{store::Store, workspace};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use nix::{dir::Dir, fcntl::OFlag, sys::stat::Mode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Instant;

const TEXT_LIMIT: u64 = 512 * 1024;

pub(crate) mod delivery;
pub(crate) use delivery::{lesson_delivery, lesson_file_matches, lesson_root_id};
mod patch;
pub(crate) use patch::append_hunk;
#[cfg(test)]
mod tests;

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) project_id: Option<String>,
    pub(crate) task_id: String,
    pub(crate) attempt_id: String,
    pub(crate) snapshot_id: String,
    pub(crate) candidate_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) index: Option<usize>,
}

// Single agent keeps its candidate on acceptance. TRIP freezes a separate
// accepted snapshot and older TRIP attempts have no workflow_run_bindings row.
// ?5 adds the isolation checks for both exports. accepted_sql adds the decision.
macro_rules! inventory_sql {
    (bound) => {
        "
    SELECT s.manifest_json, p.repository_identity, a.base_revision,
           b.id AS baseline_id, b.manifest_hash, b.manifest_json,
           CASE WHEN a.parent_attempt_id IS NULL AND COALESCE(run.family,'trip')='trip'
                     AND json_extract(w.policy_json,'$.kind')='activated_project'
                     AND b.id IS NULL THEN w.policy_json END,
           p.repository_path, w.policy_json, w.id, a.candidate_hash,
           CASE WHEN sel.workspace_mode='main_checkout' THEN b.id END AS original_checkout
    FROM tasks t JOIN projects p ON p.id=t.project_id
    JOIN attempts a ON a.task_id=t.id
    JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
    JOIN snapshots s ON s.workspace_id=w.id AND s.attempt_id=a.id
    LEFT JOIN workflow_run_bindings run ON run.attempt_id=a.id
    LEFT JOIN task_workflow_selections sel ON sel.task_id=t.id
    LEFT JOIN snapshots b ON b.id=json_extract(w.policy_json,'$.baseline_snapshot_id')
       AND b.kind='baseline' AND b.complete=1
       AND b.attempt_id IN (SELECT id FROM attempts WHERE task_id=t.id)
    WHERE t.id=?1 AND a.id=?2 AND s.id=?3 AND s.manifest_hash=?4 AND s.complete=1
      AND s.original_base=a.base_revision
      AND NOT EXISTS (
          SELECT 1 FROM task_workspace_plans q WHERE q.task_id=t.id AND (
              q.reserved_base IS NOT a.base_revision OR
              ((json_array_length(q.review_json,'$.copies')>0 OR json_array_length(q.review_json,'$.commands')>0)
               AND NOT EXISTS (
                   SELECT 1 FROM workspace_setup_runs setup WHERE setup.workspace_id=w.id AND setup.state='ready'
                     AND NOT EXISTS (
                         SELECT 1 FROM json_each(setup.inventory_json,'$.files') f
                         JOIN json_each(s.manifest_json,'$.entries') entry
                           ON json_extract(entry.value,'$.path')=json_extract(f.value,'$.path') COLLATE NOCASE
                           OR json_extract(entry.value,'$.hash')=json_extract(f.value,'$.digest'))))))
      AND (?6 IS NULL OR p.id=?6)
      AND (?5=0 OR (
          t.lifecycle='done' AND a.status='done'
          AND a.accepted_snapshot_id=s.id AND w.base_revision=a.base_revision
          AND COALESCE(sel.workspace_mode,'isolated_worktree')='isolated_worktree'
          AND (sel.family IS NULL OR sel.family=COALESCE(run.family,'trip'))
          AND COALESCE(run.family,'trip') IN ('trip','single_agent')))
      AND COALESCE(sel.workspace_mode,'isolated_worktree')=COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')
      AND ((sel.workspace_mode='main_checkout' AND b.id IS NOT NULL)
           OR (COALESCE(sel.workspace_mode,'isolated_worktree')='isolated_worktree'
               AND ((json_extract(w.policy_json,'$.baseline_snapshot_id') IS NULL
                     AND NOT EXISTS(SELECT 1 FROM task_workspace_plans plan WHERE plan.task_id=t.id
                         AND json_extract(plan.review_json,'$.input') IS NOT NULL))
                 OR (b.id IS NOT NULL AND b.id=json_extract(s.manifest_json,'$.baseline_snapshot_id')
                     AND b.original_base=a.base_revision AND b.candidate_head=a.base_revision
                     AND b.snapshot_base=a.base_revision AND b.workspace_hash=b.manifest_hash
                     AND EXISTS(SELECT 1 FROM task_workspace_plans plan
                         JOIN task_branch_owners o ON o.task_id=plan.task_id AND o.parent IS NULL
                         WHERE plan.task_id=t.id AND o.attempt_id=b.attempt_id AND o.workspace_id=b.workspace_id
                           AND plan.reserved_base=a.base_revision
                           AND json_extract(plan.review_json,'$.input.commit')=a.base_revision)))))"
    };
    () => {
        concat!(inventory_sql!(bound),"
      AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
      AND CASE WHEN run.family='single_agent' THEN
          s.kind='candidate' AND (a.accepted_snapshot_id IS NULL OR a.accepted_snapshot_id=s.id)
          AND s.id=(SELECT r.snapshot_id FROM workflow_result_bindings r
              WHERE r.attempt_id=a.id AND r.candidate_hash=s.manifest_hash AND r.state!='superseded'
                AND (?5=0 OR r.state='accepted')
                AND r.id=(SELECT id FROM workflow_result_bindings WHERE attempt_id=a.id
                          ORDER BY created_at DESC,rowid DESC LIMIT 1))
          WHEN a.accepted_snapshot_id IS NOT NULL THEN
              s.kind='accepted' AND s.id=a.accepted_snapshot_id
          ELSE s.kind='candidate' END")
    };
}

const CURRENT: &str = concat!(inventory_sql!(), " AND s.manifest_hash=a.candidate_hash");

fn accepted_sql(db: &Connection) -> Result<String> {
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    Ok(format!("{CURRENT} AND {accepted}"))
}

pub(crate) fn accepted_manifest(db: &Connection, target: &Request) -> Result<SnapshotManifest> {
    let (raw, repository): (String, String) = db
        .query_row(
            &accepted_sql(db)?,
            params![
                target.task_id,
                target.attempt_id,
                target.snapshot_id,
                target.candidate_hash,
                true,
                target.project_id
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .context("Review the current accepted result for this workflow.")?;
    manifest(
        &target.snapshot_id,
        &raw,
        &target.candidate_hash,
        &repository,
    )
}

// Historical rounds are inspectable even after a repair or a child handoff.
// They never supply the latest-result authority used by export or delivery.
const LOCAL_ROUND: &str = concat!(inventory_sql!(bound),"
  AND ?5=0 AND s.kind='candidate' AND s.workspace_hash=s.manifest_hash
  AND s.snapshot_base=s.candidate_head AND w.base_revision=a.base_revision
  AND EXISTS(SELECT 1 FROM local_review_rounds r
      JOIN task_branch_owners o ON o.attempt_id=r.attempt_id AND o.task_id=t.id AND o.workspace_id=w.id
      JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='complete' AND f.result_snapshot_id=s.id
      WHERE r.attempt_id=a.id AND r.snapshot_id=s.id AND r.candidate_hash=s.manifest_hash
        AND r.changed=1 AND r.commit_oid=s.candidate_head)");

// Only inspection may recover a cleared pointer. The selected snapshot row
// supplies both the id and hash checked against the request in inventory_sql.
fn comparison_sql() -> String {
    let projected = crate::workflow::progression::PROJECTED_CANDIDATE;
    format!(
        "{} AND (s.manifest_hash=a.candidate_hash OR (
           a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
           AND COALESCE(run.family,'trip')='trip' AND COALESCE(sel.family,'trip')='trip'
           AND t.archived_at IS NULL AND t.lifecycle IN ('in_progress','validation','awaiting_review')
           AND a.status IN ('held','needs_input','running')
           AND s.kind='candidate' AND w.state='ready' AND w.base_revision=a.base_revision
           AND s.workspace_hash=s.manifest_hash AND s.snapshot_base=s.candidate_head
           AND s.candidate_head=json_extract(s.manifest_json,'$.candidate_head')
           AND EXISTS(SELECT 1 FROM sqlite_schema WHERE name='trip_progression_decisions')
           AND s.id=json_extract(({projected}),'$.snapshot_id')))",
        inventory_sql!()
    )
}

struct LessonInventory {
    repository: String,
    root: String,
    base: String,
    raw: String,
    baseline: Option<(String, String, String)>,
    policy: String,
}

// Reuse comparison's latest-attempt and baseline checks. Acceptance of a
// Single agent candidate changes its binding state without changing its kind.
fn lesson_row<T>(
    db: &Connection,
    target: &LessonTarget,
    accepted: bool,
    read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Option<T>> {
    let source = &target.source;
    let mut sql = format!(
        "{CURRENT}
        AND t.archived_at IS NULL AND p.internal_purpose IS NULL
        AND w.base_revision=a.base_revision
        AND (sel.family IS NULL OR sel.family=COALESCE(run.family,'trip'))
        AND (?7=0 OR (t.lifecycle='done' AND a.status='done'
             AND a.human_acceptance_at IS NOT NULL AND a.accepted_snapshot_id=s.id))
        AND ((COALESCE(run.family,'trip')='trip' AND s.kind='accepted')
          OR (run.family='single_agent' AND EXISTS(
            SELECT 1 FROM workflow_result_bindings r
            WHERE r.attempt_id=a.id AND r.snapshot_id=s.id AND r.candidate_hash=s.manifest_hash
              AND r.role_result_id=?8 AND r.session_id=?9 AND r.role_generation_id=?10
              AND r.transcript_epoch=?11 AND r.selected_check_revision=?12
              AND r.id=(SELECT id FROM workflow_result_bindings WHERE attempt_id=a.id
                        ORDER BY created_at DESC,rowid DESC LIMIT 1)
              AND ((r.state='accepted' AND a.accepted_snapshot_id=s.id)
                OR (?7=0 AND r.state='awaiting_human' AND a.accepted_snapshot_id IS NULL)))))"
    );
    if accepted {
        // Serving a reference must not fetch the two inventory payloads.
        sql = format!("SELECT repository_identity,original_checkout FROM ({sql})");
    }
    Ok(db
        .query_row(
            &sql,
            params![
                source.task_id,
                source.attempt_id,
                target.snapshot_id,
                target.candidate_hash,
                false,
                source.project_id,
                accepted,
                source.result_id,
                source.session_id,
                source.role_generation_id,
                source.transcript_epoch,
                source.selected_revision
            ],
            read,
        )
        .optional()?)
}

fn remaining(deadline: Instant) -> Result<std::time::Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .context("Lesson file deadline expired")
}

pub(crate) fn prepare_lesson_file(
    store: &Store,
    target: &LessonTarget,
    deadline: Instant,
) -> Result<Option<LessonFile>> {
    remaining(deadline)?;
    let inventory = {
        let db = store
            .connection
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Lesson database unavailable"))?;
        lesson_row(&db, target, false, |row| {
            Ok(LessonInventory {
                repository: row.get(1)?,
                root: row.get(7)?,
                base: row.get(2)?,
                raw: row.get(0)?,
                baseline: match row.get(3)? {
                    Some(id) => Some((id, row.get(4)?, row.get(5)?)),
                    None => None,
                },
                policy: row.get(8)?,
            })
        })?
    };
    remaining(deadline)?;
    let Some(inventory) = inventory else {
        return Ok(None);
    };
    let target = target.clone();
    bounded_read(deadline, move || inventory.proof(&target, deadline))
}

// Synchronous callers already run on blocking capacity. A late read retains
// its permit until it exits and has no access to the store or a write path.
fn bounded_read<T: Send + 'static>(
    deadline: Instant,
    read: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    remaining(deadline)?;
    let permit = READS.try_acquire().context("Lesson file reads busy")?;
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let work = move || {
        let _permit = permit;
        let _ = send.send(remaining(deadline).and_then(|_| read()));
    };
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn_blocking(work);
    } else {
        std::thread::Builder::new().spawn(work)?;
    }
    let result = receive.recv_timeout(remaining(deadline)?)?;
    remaining(deadline)?;
    result
}

impl LessonInventory {
    fn proof(self, target: &LessonTarget, deadline: Instant) -> Result<Option<LessonFile>> {
        remaining(deadline)?;
        let candidate = manifest(
            &target.snapshot_id,
            &self.raw,
            &target.candidate_hash,
            &self.repository,
        )?;
        ensure!(
            candidate.original_base == self.base,
            "Incorrect lesson base"
        );
        let path = target.source.path.as_str();
        let Ok(index) = candidate
            .entries
            .binary_search_by(|e| e.path.as_str().cmp(path))
        else {
            return Ok(None);
        };
        let entry = &candidate.entries[index];
        if !valid_saved_path(path)
            || entry.deleted
            || entry.kind != "file"
            || entry.symlink_target.is_some()
            || entry.bytes > TEXT_LIMIT
            || !matches!(entry.mode, 0o100644 | 0o100755)
        {
            return Ok(None);
        }
        let hash = entry.hash.as_ref().context("Missing lesson file hash")?;
        let policy: Value = serde_json::from_str(&self.policy)?;
        if policy["files"].get(path).and_then(Value::as_str) == Some(hash.as_str()) {
            return Ok(None);
        }
        remaining(deadline)?;
        let root = Path::new(&self.root);
        let repo = workspace::inspect_for_registration(root)?;
        ensure!(
            repo.identity == self.repository,
            "Lesson repository changed"
        );
        remaining(deadline)?;
        let changed = if let Some((id, baseline_hash, raw)) = self.baseline {
            ensure!(
                candidate.baseline_snapshot_id.as_ref() == Some(&id),
                "Incorrect lesson baseline"
            );
            if let Some(identity) = policy.get("checkout_identity") {
                ensure!(
                    *identity == workspace::checkout_identity(&repo)?,
                    "Lesson checkout changed"
                );
            }
            let baseline = manifest(&id, &raw, &baseline_hash, &self.repository)?;
            let before = baseline
                .entries
                .binary_search_by(|e| e.path.as_str().cmp(path))
                .ok()
                .map(|i| &baseline.entries[i])
                .filter(|e| !e.deleted);
            let listed = candidate
                .task_changed_paths
                .binary_search_by(|p| p.as_str().cmp(path))
                .is_ok();
            ensure!(
                listed == (before != Some(entry)),
                "Inconsistent lesson checkout delta"
            );
            listed
                && before.is_none_or(|e| e.kind == "file" && matches!(e.mode, 0o100644 | 0o100755))
        } else {
            ensure!(
                candidate.baseline_snapshot_id.is_none(),
                "Missing lesson baseline"
            );
            let mut changed = false;
            isolated_changes(&candidate, Some(index), TEXT_LIMIT, |changes| {
                changed = changes.iter().any(|change| {
                    change.before_bytes <= TEXT_LIMIT
                        && change
                            .before_mode
                            .is_none_or(|m| matches!(m, 0o100644 | 0o100755))
                });
                Ok(())
            })?;
            changed
        };
        Ok(changed.then(|| LessonFile {
            hash: hash.clone(),
            size: entry.bytes,
            mode: entry.mode,
        }))
    }
}

fn manifest(id: &str, raw: &str, hash: &str, repository: &str) -> Result<SnapshotManifest> {
    let saved: SnapshotManifest = serde_json::from_str(raw)?;
    let total = saved.entries.iter().try_fold(0u64, |sum, entry| {
        sum.checked_add(entry.bytes)
            .filter(|_| entry.bytes <= super::FILE_LIMIT)
    });
    ensure!(
        uuid::Uuid::parse_str(id)?.to_string() == id
            && total == Some(saved.total_bytes)
            && saved.total_bytes <= super::SNAPSHOT_LIMIT
            && saved.schema == 2
            && saved.repository_identity == repository
            && crate::store::json_hash(&saved)? == hash
            && saved
                .entries
                .windows(2)
                .all(|pair| pair[0].path < pair[1].path),
        "Invalid saved inventory"
    );
    Ok(saved)
}

#[derive(PartialEq)]
pub(crate) enum View {
    Comparison,
    SinceReview(String),
    AcceptedPatch,
    AcceptedFiles,
}

#[derive(PartialEq)]
struct PreviousReview {
    id: String,
    hash: String,
    base: String,
    raw: String,
}

// Walk past a terminal replan only when its own event confirms the link.
// A parent attempt by itself does not establish a user review.
fn previous_review(
    db: &Connection,
    request: &Request,
    repository: &str,
    include_files: bool,
) -> Result<Option<PreviousReview>> {
    if let Some(review)=db.query_row(
        "SELECT s.id,s.manifest_hash,s.original_base,CASE WHEN ?4 THEN s.manifest_json ELSE '' END
         FROM local_review_rounds current JOIN task_branch_owners o ON o.attempt_id=current.attempt_id
         JOIN local_review_rounds prior ON prior.commit_oid=current.parent AND prior.changed=1
         JOIN task_branch_owners previous ON previous.attempt_id=prior.attempt_id AND previous.task_id=o.task_id
         JOIN snapshots s ON s.id=prior.snapshot_id AND s.attempt_id=prior.attempt_id AND s.complete=1
            AND s.workspace_id=previous.workspace_id AND s.manifest_hash=prior.candidate_hash
            AND s.workspace_hash=s.manifest_hash AND s.candidate_head=prior.commit_oid
         JOIN workspaces w ON w.id=s.workspace_id AND w.repository_identity=?3
         WHERE current.attempt_id=?1 AND o.task_id=?2 AND current.candidate_hash=?5 AND current.changed=1
           AND prior.rowid<current.rowid ORDER BY prior.rowid DESC LIMIT 1",
        params![request.attempt_id,request.task_id,repository,include_files,request.candidate_hash],
        |r|Ok(PreviousReview{id:r.get(0)?,hash:r.get(1)?,base:r.get(2)?,raw:r.get(3)?})).optional()?{
        return Ok(Some(review));
    }
    Ok(db.query_row(
        "WITH RECURSIVE lineage(id) AS (
             SELECT id FROM attempts WHERE id=?1 AND task_id=?2
             UNION
             SELECT parent.id FROM lineage
             JOIN attempts child ON child.id=lineage.id
             JOIN rework_intents i ON i.new_attempt_id=child.id AND i.state='completed'
             JOIN attempts parent ON parent.id=i.parent_attempt_id AND parent.id=child.parent_attempt_id
                 AND parent.task_id=?2 AND parent.status='reworked'
             JOIN audit_events e ON e.operation_id=i.operation_id AND e.entity_id=child.id
                 AND e.entity_kind='attempt' AND e.event_code='rework.terminal_replan.created'
         )
         SELECT s.id,s.manifest_hash,parent.base_revision,CASE WHEN ?4 THEN s.manifest_json ELSE '' END
         FROM lineage JOIN attempts child ON child.id=lineage.id
         JOIN rework_intents i ON i.new_attempt_id=child.id AND i.state='completed'
         JOIN attempts parent ON parent.id=i.parent_attempt_id AND parent.id=child.parent_attempt_id
             AND parent.task_id=?2 AND parent.status='reworked'
         JOIN workspaces w ON w.attempt_id=parent.id AND w.repository_identity=?3
         JOIN snapshots s ON s.id=i.snapshot_id AND s.attempt_id=parent.id AND s.workspace_id=w.id
             AND s.complete=1 AND s.manifest_hash=parent.candidate_hash AND s.original_base=parent.base_revision
         LEFT JOIN workflow_run_bindings run ON run.attempt_id=child.id
         LEFT JOIN workflow_run_bindings prior ON prior.attempt_id=parent.id
         WHERE NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.operation_id=i.operation_id
             AND e.event_code='rework.terminal_replan.created')
         AND ((COALESCE(run.family,'trip')='trip' AND COALESCE(prior.family,'trip')='trip'
              AND s.kind='accepted' AND s.id=parent.accepted_snapshot_id
              AND EXISTS(SELECT 1 FROM audit_events e WHERE e.operation_id=i.operation_id
                  AND e.entity_id=child.id AND e.actor_kind='human' AND e.entity_kind='attempt'
                  AND e.event_code='rework.lineage.created'))
           OR (run.family='single_agent' AND prior.family='single_agent'
              AND run.parent_attempt_id=parent.id AND run.source_snapshot_id=s.id AND s.kind='candidate'
              AND EXISTS(SELECT 1 FROM workflow_result_acceptances d
                  JOIN workflow_result_bindings b ON b.id=d.result_binding_id AND b.attempt_id=parent.id
                  WHERE d.operation_id=i.operation_id AND d.child_attempt_id=child.id
                    AND d.decision='changes_requested' AND b.state='changes_requested'
                    AND d.candidate_hash=s.manifest_hash AND b.candidate_hash=s.manifest_hash AND b.snapshot_id=s.id)
              AND NOT EXISTS(SELECT 1 FROM single_agent_repair_receipts WHERE child_attempt_id=child.id)))",
        params![request.attempt_id, request.task_id, repository, include_files],
        |row| Ok(PreviousReview {
            id: row.get(0)?,
            hash: row.get(1)?,
            base: row.get(2)?,
            raw: row.get(3)?,
        }),
    ).optional()?)
}

pub(crate) fn read(store: &Store, artifacts: &Path, request: Request, view: View) -> Result<Value> {
    let export = matches!(view, View::AcceptedFiles | View::AcceptedPatch);
    ensure!(
        request.project_id.is_some() == (view == View::AcceptedFiles),
        "Invalid project binding"
    );
    ensure!(
        view != View::AcceptedPatch || request.index.is_none(),
        "Cannot export a partial result"
    );
    let args = params![
        request.task_id,
        request.attempt_id,
        request.snapshot_id,
        request.candidate_hash,
        export,
        request.project_id
    ];
    let historical = matches!(view, View::Comparison | View::SinceReview(_))
        && crate::workspace::branch::managed(&*store.lock()?, &request.attempt_id)?;
    let comparison = if export {
        Some(accepted_sql(&*store.lock()?)?)
    } else if historical {
        Some(format!("{CURRENT} UNION ALL {LOCAL_ROUND}"))
    } else {
        (view == View::Comparison).then(comparison_sql)
    };
    let sql = comparison.as_deref().unwrap_or(CURRENT);
    let (
        raw,
        repository,
        base,
        original,
        policy,
        workspace_id,
        active_hash,
        workspace_policy,
        original_checkout,
    ) = store.lock()?.query_row(sql, args, |row| {
        let original = match row.get::<_, Option<String>>(3)? {
            Some(id) => Some((id, row.get::<_, String>(4)?, row.get::<_, String>(5)?)),
            None => None,
        };
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            original,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, String>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, String>(8)?,
            row.get::<_, Option<String>>("original_checkout")?,
        ))
    })?;
    let candidate = manifest(
        &request.snapshot_id,
        &raw,
        &request.candidate_hash,
        &repository,
    )?;
    ensure!(candidate.original_base == base, "Incorrect attempt base");
    let mut response = serde_json::to_value(&request)?;
    if !export {
        response["index"] = json!(request.index);
    }
    // Isolated input snapshots supply frozen bytes. The public baseline is their commit.
    response["baseline"] = json!(original_checkout.as_ref().unwrap_or(&base));
    let previous = match &view {
        View::SinceReview(id) => {
            let review = previous_review(&*store.lock()?, &request, &repository, true)?
                .filter(|v| &v.id == id)
                .context("Previous review changed")?;
            response["baseline"] = json!(id);
            Some(review)
        }
        View::Comparison if request.index.is_none() && (active_hash.is_some() || historical) => {
            if let Some(review) = previous_review(&*store.lock()?, &request, &repository, false)? {
                response["review_snapshot_id"] = json!(review.id);
            }
            None
        }
        _ => None,
    };
    let mut files = Vec::new();
    let mut list_bytes = 0usize;
    let mut patch = patch::Patch::default();
    let mut visit = |changes: &mut [Change<'_>]| -> Result<()> {
        if view == View::Comparison {
            if let Some(policy) = policy.as_deref() {
                identify_setup_files(changes, policy);
            }
        }
        for change in changes {
            if export {
                patch.push(change, artifacts, &request.snapshot_id)?;
                continue;
            }
            let content = change.content(artifacts, &request.snapshot_id)?;
            let file = change.file(&content)?;
            if request.index.is_some() {
                response["file"] = file;
                response["content"] = serde_json::to_value(content)?;
            } else {
                list_bytes = list_bytes
                    .checked_add(serde_json::to_vec(&file)?.len() + 1)
                    .context("Comparison size overflow")?;
                ensure!(
                    list_bytes <= 15 * 1024 * 1024,
                    "Comparison exceeds the desktop reply limit"
                );
                files.push(file);
            }
        }
        Ok(())
    };
    if let Some(review) = &previous {
        let saved = manifest(&review.id, &review.raw, &review.hash, &repository)?;
        ensure!(
            saved.original_base == review.base
                && saved.baseline_snapshot_id == candidate.baseline_snapshot_id
                && candidate.baseline_snapshot_id.as_ref() == original.as_ref().map(|b| &b.0),
            "Inconsistent review baseline"
        );
        let paths = super::task_changed_paths(&saved, &candidate)?;
        visit(&mut saved_changes(
            &review.id,
            &saved,
            &candidate,
            &paths,
            request.index,
        ))?;
    } else if view == View::AcceptedFiles {
        if let Some((id, hash, raw)) = &original {
            ensure!(
                candidate.baseline_snapshot_id.as_ref() == Some(id),
                "Incorrect selected input."
            );
            let baseline = manifest(id, raw, hash, &repository)?;
            ensure!(
                super::task_changed_paths(&baseline, &candidate)? == candidate.task_changed_paths,
                "Incorrect selected input changes."
            );
            let mut delta = candidate.clone();
            delta
                .entries
                .retain(|e| candidate.task_changed_paths.binary_search(&e.path).is_ok());
            delta.total_bytes = delta.entries.iter().map(|e| e.bytes).sum();
            accepted_files(artifacts, &delta, &request, &mut response)?;
        } else {
            ensure!(candidate.baseline_snapshot_id.is_none(), "Missing baseline");
            accepted_files(artifacts, &candidate, &request, &mut response)?;
        }
    } else if let Some((id, hash, raw)) = &original {
        ensure!(
            candidate.baseline_snapshot_id.as_deref() == Some(id.as_str()),
            "Incorrect baseline"
        );
        let baseline = manifest(id, raw, hash, &repository)?;
        visit(&mut main_changes(&baseline, &candidate, request.index)?)?;
    } else {
        ensure!(candidate.baseline_snapshot_id.is_none(), "Missing baseline");
        isolated_changes(&candidate, request.index, super::SNAPSHOT_LIMIT, visit)?;
    }
    if view == View::AcceptedPatch {
        response
            .as_object_mut()
            .context("Missing request")?
            .remove("index");
        patch.finish(&mut response);
    } else if !export && request.index.is_some() {
        ensure!(response.get("file").is_some(), "No such change");
    } else if !export {
        response["files"] = Value::Array(files);
    }
    ensure!(
        serde_json::to_vec(&response)?.len() <= 16 * 1024 * 1024 - 4096,
        "Comparison exceeds the desktop reply limit"
    );
    // The store lock is released during filesystem and Git reads.
    let db = store.lock()?;
    ensure!(
        db.query_row(sql, args, |row| {
            let baseline = match row.get::<_, Option<String>>(3)? {
                Some(id) => Some((id, row.get::<_, String>(4)?, row.get::<_, String>(5)?)),
                None => None,
            };
            Ok(
                row.get_ref(0)? == rusqlite::types::ValueRef::Text(raw.as_bytes())
                    && row.get::<_, String>(1)? == repository
                    && row.get::<_, String>(2)? == base
                    && baseline == original
                    && row.get::<_, Option<String>>("original_checkout")? == original_checkout
                    && row.get::<_, Option<String>>(6)? == policy
                    && row.get::<_, String>(8)? == workspace_policy
                    && row.get::<_, String>(9)? == workspace_id
                    && row.get::<_, Option<String>>(10)? == active_hash,
            )
        })?,
        "Candidate changed"
    );
    if previous.is_some() {
        ensure!(
            previous_review(&db, &request, &repository, true)? == previous,
            "Previous review changed"
        );
    }
    Ok(response)
}

// A full saved copy can exceed the desktop envelope. A page fits one maximum
// (10 MiB) file or multiple smaller files, with room for base64 and metadata.
// Only the hash-bound inventory supplies paths. Never traverse a caller's path.
fn accepted_files(
    artifacts: &Path,
    candidate: &SnapshotManifest,
    request: &Request,
    response: &mut Value,
) -> Result<()> {
    let start = request.index.context("Missing starting index")?;
    ensure!(
        (start == 0 || start < candidate.entries.len())
            && candidate.total_bytes <= super::SNAPSHOT_LIMIT,
        "Invalid saved copy bounds"
    );
    let mut entries = Vec::new();
    let mut bytes = 0u64;
    let mut metadata = 0usize;
    for entry in &candidate.entries[start..] {
        ensure!(entry.bytes <= super::FILE_LIMIT, "Invalid saved file size");
        bytes = bytes
            .checked_add(entry.bytes)
            .context("Saved copy size overflow")?;
        metadata = metadata
            .checked_add(serde_json::to_vec(entry)?.len() + 16)
            .context("Saved metadata size overflow")?;
        if bytes > super::FILE_LIMIT || metadata > 512 * 1024 {
            ensure!(!entries.is_empty(), "Saved path is too long");
            break;
        }
        let mut value = serde_json::to_value(entry)?;
        if entry.deleted {
            ensure!(
                entry.kind == "deleted" && valid_saved_path(&entry.path),
                "Invalid deletion"
            );
        } else {
            let data = saved_bytes(artifacts, &request.snapshot_id, entry)?;
            if entry.kind == "symlink" {
                let link = Path::new(std::str::from_utf8(&data)?);
                ensure!(
                    !link.is_absolute()
                        && !link
                            .components()
                            .any(|c| c == std::path::Component::ParentDir),
                    "Invalid saved link"
                );
            } else {
                value["data"] = Value::String(STANDARD.encode(data));
            }
        }
        entries.push(value);
    }
    response["entries"] = Value::Array(entries);
    response["entry_count"] = json!(candidate.entries.len());
    response["total_bytes"] = json!(candidate.total_bytes);
    Ok(())
}

// Keep every Git difference. Only additions that match the original preparation
// can be grouped. Reauthorized or inherited guidance may include task edits.
fn identify_setup_files(changes: &mut [Change<'_>], policy: &str) {
    let Ok(policy) = crate::trip::validate_materialized_policy(policy) else {
        return;
    };
    let original = [
        "guidance_reauthorizations",
        "rework_guidance_sources",
        "migration_guidance",
    ]
    .iter()
    .all(|key| policy.get(*key).is_none());
    for change in changes {
        let Some(expected) = policy["files"].get(change.path).and_then(Value::as_str) else {
            continue;
        };
        let unchanged = original
            && change.before_mode.is_none()
            && change.after_mode == Some(0o100644)
            && change.after.is_some_and(|entry| {
                entry.kind == "file" && entry.hash.as_deref() == Some(expected)
            });
        change.setup = Some(if unchanged { "unchanged" } else { "review" });
    }
}

#[derive(Serialize)]
struct Change<'a> {
    index: usize,
    path: &'a str,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<&'static str>,
    before_mode: Option<u32>,
    after_mode: Option<u32>,
    before_bytes: u64,
    after_bytes: u64,
    #[serde(skip)]
    before: Before<'a>,
    #[serde(skip)]
    after: Option<&'a SnapshotEntry>,
}

enum Before<'a> {
    Missing,
    Saved(&'a str, &'a SnapshotEntry),
    Git {
        mode: u32,
        size: u64,
        bytes: Option<Vec<u8>>,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Content {
    Text { before: String, after: String },
    Binary,
    TooLarge,
}

impl Content {
    fn preview_kind(&self) -> &'static str {
        // Match DiffViewer's byte-based LF splitting, including the terminator.
        let exceeds_lines = |text: &str| {
            text.split_inclusive('\n')
                .enumerate()
                .any(|(i, line)| i >= 20_000 || line.len() > 16_384)
        };
        match self {
            Self::TooLarge => "too_large",
            Self::Binary => "binary",
            Self::Text { before, after } if exceeds_lines(before) || exceeds_lines(after) => {
                "line_limit"
            }
            Self::Text { .. } => "text",
        }
    }
}

fn size(entry: &SnapshotEntry) -> u64 {
    entry
        .symlink_target
        .as_ref()
        .map_or(entry.bytes, |s| s.len() as u64)
}

impl<'a> Change<'a> {
    fn new(
        index: usize,
        path: &'a str,
        before: Before<'a>,
        after: Option<&'a SnapshotEntry>,
        main: bool,
    ) -> Self {
        let (before_mode, before_bytes) = match &before {
            Before::Missing => (None, 0),
            Before::Saved(_, entry) => (Some(entry.mode), size(entry)),
            Before::Git { mode, size, .. } => (Some(*mode), *size),
        };
        let status = if before_mode.is_none() {
            "added"
        } else if after.is_none() {
            "deleted"
        } else {
            "modified"
        };
        let after_mode = after.map(|entry| {
            if main {
                entry.mode
            } else {
                super::expected_git_mode(entry)
            }
        });
        Self {
            index,
            path,
            status,
            setup: None,
            before_mode,
            after_mode,
            before_bytes,
            after_bytes: after.map_or(0, size),
            before,
            after,
        }
    }

    fn file(&self, content: &Content) -> Result<Value> {
        let mut file = serde_json::to_value(self)?;
        file["preview_kind"] = json!(content.preview_kind());
        Ok(file)
    }

    fn content(&self, artifacts: &Path, id: &str) -> Result<Content> {
        if self.before_bytes.max(self.after_bytes) > TEXT_LIMIT {
            if let Before::Saved(baseline, entry) = &self.before {
                saved_bytes(artifacts, baseline, entry)?;
            }
            if let Some(entry) = self.after {
                saved_bytes(artifacts, id, entry)?;
            }
            return Ok(Content::TooLarge);
        }
        let before = match &self.before {
            Before::Missing => Vec::new(),
            Before::Git { bytes, .. } => bytes.clone().context("Missing original Git content")?,
            Before::Saved(baseline, entry) => saved_bytes(artifacts, baseline, entry)?,
        };
        let after = match self.after {
            None => Vec::new(),
            Some(entry) => saved_bytes(artifacts, id, entry)?,
        };
        match (String::from_utf8(before), String::from_utf8(after)) {
            (Ok(before), Ok(after)) if !before.contains('\0') && !after.contains('\0') => {
                Ok(Content::Text { before, after })
            }
            _ => Ok(Content::Binary),
        }
    }
}

fn main_changes<'a>(
    baseline: &'a SnapshotManifest,
    candidate: &'a SnapshotManifest,
    index: Option<usize>,
) -> Result<Vec<Change<'a>>> {
    let baseline_id = candidate
        .baseline_snapshot_id
        .as_deref()
        .context("Missing checkout baseline")?;
    ensure!(
        candidate.task_changed_paths == super::task_changed_paths(baseline, candidate)?,
        "Inconsistent checkout delta"
    );
    Ok(saved_changes(
        baseline_id,
        baseline,
        candidate,
        &candidate.task_changed_paths,
        index,
    ))
}

fn saved_changes<'a>(
    baseline_id: &'a str,
    baseline: &'a SnapshotManifest,
    candidate: &'a SnapshotManifest,
    paths: &'a [String],
    index: Option<usize>,
) -> Vec<Change<'a>> {
    let lookup = |manifest: &'a SnapshotManifest, path: &str| {
        manifest
            .entries
            .binary_search_by(|entry| entry.path.as_str().cmp(path))
            .ok()
            .map(|index| &manifest.entries[index])
            .filter(|entry| !entry.deleted)
    };
    paths
        .iter()
        .enumerate()
        .filter(|(i, _)| index.is_none_or(|wanted| wanted == *i))
        .map(|(i, path)| {
            let before = lookup(baseline, path)
                .map_or(Before::Missing, |entry| Before::Saved(baseline_id, entry));
            Change::new(i, path, before, lookup(candidate, path), true)
        })
        .collect()
}

fn isolated_changes(
    candidate: &SnapshotManifest,
    index: Option<usize>,
    batch_bytes: u64,
    visit: impl FnMut(&mut [Change<'_>]) -> Result<()>,
) -> Result<()> {
    isolated_changes_at(
        candidate,
        &candidate.original_base,
        index,
        batch_bytes,
        visit,
    )
}

pub(crate) fn require_review_bounds(candidate: &SnapshotManifest) -> Result<()> {
    for commit in
        std::collections::BTreeSet::from([&candidate.original_base, &candidate.candidate_head])
    {
        let mut count = 0usize;
        let mut bytes = 0u64;
        isolated_changes_at(candidate, commit, None, super::SNAPSHOT_LIMIT, |changes| {
            count = count
                .checked_add(changes.len())
                .context("Change count overflow")?;
            ensure!(count <= super::REVIEW_PATH_LIMIT,
                "Split this change before review. Each round and the full task can change up to 256 paths.");
            for change in changes {
                let size = change.before_bytes.max(change.after_bytes);
                bytes = bytes.checked_add(size).context("Review size overflow")?;
                ensure!(size <= super::FILE_LIMIT && bytes <= super::SNAPSHOT_LIMIT,
                    "Split this change before review. Changes must fit 10 MiB per path and 100 MiB total.");
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn isolated_changes_at(
    candidate: &SnapshotManifest,
    commit: &str,
    index: Option<usize>,
    batch_bytes: u64,
    mut visit: impl FnMut(&mut [Change<'_>]) -> Result<()>,
) -> Result<()> {
    // Address the registered Git directory directly. No status, HEAD, index,
    // checkout filters or candidate worktree participate in the comparison.
    let common = Path::new(
        candidate
            .repository_identity
            .strip_prefix("git:")
            .context("Missing Git identity")?,
    );
    ensure!(
        common.is_absolute()
            && common.canonicalize()? == common
            && matches!(commit.len(), 40 | 64)
            && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid Git base"
    );
    let entries = match index {
        Some(i) => std::slice::from_ref(candidate.entries.get(i).context("Invalid change index")?),
        None => &candidate.entries[..],
    };
    // Disable Git replacements and implicit network fetches for this read.
    let frozen_git = || -> Result<std::process::Command> {
        let mut command = workspace::read_only_git_command(common)?;
        command.env("GIT_DIR", common);
        Ok(command)
    };
    let tree = super::tree_blobs(frozen_git()?, commit, entries, true)?
        .into_iter()
        .map(|item| (item.path, item))
        .collect::<BTreeMap<_, _>>();
    // Deleted and replaced originals need not fit the saved snapshot's size
    // limit. Consume bounded batches in manifest order and release each batch
    // before fetching the next. A selected preview still reads just one blob.
    let mut start = 0;
    while start < entries.len() {
        let mut objects = Vec::new();
        let mut end = start;
        let mut total = 0u64;
        for entry in &entries[start..] {
            if let Some(blob) = tree.get(entry.path.as_str()) {
                if blob.size <= super::FILE_LIMIT {
                    let next = total
                        .checked_add(blob.size)
                        .context("Git batch size overflow")?;
                    if !objects.is_empty() && next > batch_bytes {
                        break;
                    }
                    total = next;
                    objects.push((blob.oid.as_str(), blob.path));
                }
            }
            end += 1;
        }
        let mut bytes = if objects.is_empty() {
            BTreeMap::new()
        } else {
            let blobs = workspace::snapshot_blobs(
                common,
                frozen_git()?,
                &objects,
                super::FILE_LIMIT as usize,
                super::SNAPSHOT_LIMIT as usize,
            )?;
            objects
                .iter()
                .zip(blobs)
                .map(|((_, path), blob)| Ok((*path, blob.context("Missing Git blob")?)))
                .collect::<Result<BTreeMap<_, _>>>()?
        };
        let mut changes = Vec::new();
        for (i, entry) in entries[start..end].iter().enumerate() {
            let path = entry.path.as_str();
            let before = if let Some(blob) = tree.get(path) {
                let data = bytes.remove(path);
                if let Some(data) = &data {
                    ensure!(data.len() as u64 == blob.size, "Incorrect Git blob length");
                    if super::expected_git_mode(entry) == blob.mode
                        && match entry.kind.as_str() {
                            "file" => Some(hex::encode(Sha256::digest(data))) == entry.hash,
                            "symlink" => entry
                                .symlink_target
                                .as_ref()
                                .is_some_and(|link| link.as_bytes() == data),
                            _ => false,
                        }
                    {
                        continue;
                    }
                }
                Before::Git {
                    mode: blob.mode,
                    size: blob.size,
                    bytes: data,
                }
            } else if entry.deleted {
                continue;
            } else {
                Before::Missing
            };
            changes.push(Change::new(
                index.unwrap_or(start + i),
                path,
                before,
                (!entry.deleted).then_some(entry),
                false,
            ));
        }
        visit(&mut changes)?;
        start = end;
    }
    Ok(())
}

// Capture reserves metadata only in the snapshot root. Nested files or
// directories with the same name belong to the project.
fn valid_saved_path(path: &str) -> bool {
    path.split('/').enumerate().all(|(index, part)| {
        !matches!(part, "" | "." | "..")
            && !part.contains('\0')
            && !part.eq_ignore_ascii_case(".git")
            && (index != 0 || part != super::METADATA_DIR)
    })
}

// Walk by directory descriptor so a replaced ancestor cannot redirect a read.
fn saved_bytes(artifacts: &Path, id: &str, entry: &SnapshotEntry) -> Result<Vec<u8>> {
    ensure!(
        uuid::Uuid::parse_str(id)?.to_string() == id && valid_saved_path(&entry.path),
        "Invalid saved path"
    );
    let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK;
    let directory = flags | OFlag::O_DIRECTORY;
    let mode = Mode::empty();
    let mut parent = Dir::open(artifacts, directory, mode)?;
    let mut parts = entry.path.split('/');
    let name = parts.next_back().context("Missing filename")?;
    for part in ["snapshots", id].into_iter().chain(parts) {
        parent = Dir::openat(Some(parent.as_raw_fd()), part, directory, mode)?;
    }
    let fd = Some(parent.as_raw_fd());
    if entry.kind == "symlink" {
        let link = nix::fcntl::readlinkat(fd, name)?;
        ensure!(
            entry.symlink_target.as_deref() == Some(link.to_str().context("Invalid link")?),
            "Snapshot link changed"
        );
        return Ok(link.as_encoded_bytes().to_vec());
    }
    ensure!(entry.kind == "file", "Unsupported saved entry");
    let raw = nix::fcntl::openat(fd, name, flags, mode)?;
    // SAFETY: openat returned a fresh owned descriptor, transferred exactly once.
    let file = unsafe { std::fs::File::from_raw_fd(raw) };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.len() == entry.bytes
            && (meta.mode() & 0o777) == (entry.mode & 0o777),
        "Saved file changed"
    );
    let mut data = Vec::new();
    file.take(super::FILE_LIMIT + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == entry.bytes && Some(hex::encode(Sha256::digest(&data))) == entry.hash,
        "Snapshot hash mismatch"
    );
    Ok(data)
}

#[cfg(test)]
#[test]
fn snapshot_diff_cleared_trip_pointer_only_inspects_latest_saved_candidate() -> Result<()> {
    let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
    let db = app.store.lock()?;
    db.execute_batch(
        "UPDATE attempts SET phase='needs_input',candidate_hash=NULL WHERE id='attempt';
         INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
            policy_json,state,created_at,updated_at)
         VALUES('w','attempt','server-boundary-project','unused','base','base','{}','ready','now','now');
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
            created_at,original_base,candidate_head,workspace_id,workspace_hash)
         VALUES('old','attempt','candidate','base','first','{\"candidate_head\":\"base\"}',1,'now','base','base','w','first'),
               ('new','attempt','candidate','base','second','{\"candidate_head\":\"base\"}',1,'now','base','base','w','second');",
    )?;
    let comparison = comparison_sql();
    let matches = |sql: &str, id: &str, hash: &str| -> Result<bool> {
        Ok(db
            .query_row(
                sql,
                params!["task", "attempt", id, hash, false, Option::<String>::None],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    };
    assert!(matches(&comparison, "new", "second")?);
    assert!(!matches(CURRENT, "new", "second")?);
    assert!(!matches(&comparison, "old", "first")?);
    assert!(!matches(&comparison, "new", "first")?);
    db.execute(
        "UPDATE snapshots SET workspace_hash='changed' WHERE id='new'",
        [],
    )?;
    assert!(!matches(&comparison, "new", "second")?);
    assert!(!matches(&comparison, "old", "first")?);
    // A new publication can reuse an older immutable snapshot.
    db.execute(
        "INSERT INTO freeze_intents(id,attempt_id,kind,state,result_snapshot_id,created_at,updated_at)
         VALUES('republished','attempt','candidate','complete','old','now','now')",
        [],
    )?;
    assert!(matches(&comparison, "old", "first")?);
    db.execute("UPDATE attempts SET candidate_hash='different'", [])?;
    assert!(!matches(&comparison, "old", "first")?);
    drop(db);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
