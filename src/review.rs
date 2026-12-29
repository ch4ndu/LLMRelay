pub(crate) mod replacement;

use crate::delivery::target::gate::{self, Step};
use crate::operations::target_admission;
use crate::snapshot::SnapshotManifest;
use crate::store::Store;
use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(crate) struct SingleAgentReviewDeferred(pub(crate) String);

impl std::fmt::Display for SingleAgentReviewDeferred {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for SingleAgentReviewDeferred {}

pub(crate) fn ordinary_code_review_cap_reached(
    connection: &Connection,
    attempt_id: &str,
) -> Result<bool> {
    let (budgets, exhausted) = if crate::workflow::progression::installed(connection)? {
        ("trip_review_balances", "b.initial_left+b.extension_left=0")
    } else {
        (
            "review_budgets",
            "b.spent>=b.initial_allowance+b.extension_allowance",
        )
    };
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM attempts a
         JOIN {budgets} b ON b.attempt_id=a.id AND b.review_kind='code'
         WHERE a.id=?1 AND a.phase IN ('implementation','code_review')
           AND a.candidate_hash IS NOT NULL AND a.final_repair_round=0
           AND {exhausted}
           AND NOT EXISTS(SELECT 1 FROM review_requests r WHERE r.attempt_id=a.id
             AND r.review_kind='code' AND (r.delivery_state IN ('reserved','launching','delivered','ambiguous')
               OR (r.candidate_hash=a.candidate_hash AND r.delivery_state='finished' AND r.verdict='approved'))))"
    );
    Ok(connection.query_row(&sql, [attempt_id], |row| row.get(0))?)
}

/// Writer authority comes from the TRIP implementer role or from the
/// workspace-write authority of a generation's bound execution policy. A bound
/// policy whose authority cannot be read counts as a writer, so an unknown
/// policy never lets a capture race it. `?1` is the attempt.
pub(crate) const ACTIVE_WRITER_SQL: &str = "SELECT EXISTS(SELECT 1 FROM sessions s
    JOIN role_generations rg ON rg.id=s.role_generation_id
    WHERE rg.attempt_id=?1 AND s.status NOT IN ('exited','launch_failed')
      AND (rg.role='implementer' OR EXISTS(SELECT 1 FROM execution_bindings eb
        WHERE eb.role_generation_id=rg.id
          AND COALESCE((SELECT r.authority FROM workflow_run_profiles rp
            JOIN agent_profile_revisions r ON r.id=rp.profile_revision_id AND r.policy_hash=eb.policy_hash
            WHERE rp.attempt_id=eb.attempt_id AND rp.slot_key=eb.slot_key),'workspace_write')='workspace_write')))";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnansweredReview {
    pub attempt_id: String,
    pub request_id: String,
    pub session_id: String,
    pub generation_id: String,
    pub transcript_epoch: String,
    pub missing_native_history: bool,
}

pub(crate) fn unanswered_ordinary_review(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<UnansweredReview>> {
    connection.query_row(
        &format!("SELECT r.id,s.id,g.id,s.transcript_epoch,COALESCE(s.native_session_id,'')=''
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN review_requests r ON r.attempt_id=a.id AND r.delivery_state='delivered' AND r.verdict IS NULL
           AND ((a.phase='code_review' AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash)
             OR (a.phase='plan_review' AND r.review_kind='plan' AND r.candidate_hash=a.plan_hash))
         JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=a.id AND g.status='exited'
           AND ((r.review_kind='code' AND g.role='code_reviewer') OR (r.review_kind='plan' AND g.role='plan_reviewer'))
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.effective_generation_id=g.id
           AND rs.revision=r.settings_revision AND g.config_revision=rs.revision
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.status='exited'
           AND s.validation_cell IS NULL AND json_extract(s.exit_json,'$.process_group_quiescent')=1
         WHERE a.id=?1 AND a.final_repair_round=0 AND a.status='running'
           AND t.lifecycle='in_progress' AND t.attention='none' AND t.archived_at IS NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC LIMIT 1)
           AND s.id=(SELECT id FROM sessions WHERE role_generation_id=g.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM role_results result WHERE result.session_id=s.id
             AND result.role_generation_id=g.id AND json_extract(result.metadata_json,'$.review_request_id')=r.id)
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
           AND NOT EXISTS(SELECT 1 FROM switch_intents WHERE attempt_id=a.id AND state NOT IN {switch_settled})
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND state NOT IN ('finished','cancelled','superseded','rejected','failed','abandoned')
             AND NOT (kind='transition_proposal' AND state='proposed'))
         ORDER BY r.created_at DESC,r.rowid DESC LIMIT 1", switch_settled = crate::store::SWITCH_SETTLED_STATES_SQL),
        params![attempt_id], |row| Ok(UnansweredReview {
            attempt_id: attempt_id.into(), request_id: row.get(0)?, session_id: row.get(1)?,
            generation_id: row.get(2)?, transcript_epoch: row.get(3)?, missing_native_history: row.get(4)?,
        }),
    ).optional().map_err(Into::into)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReviewDispatch {
    pub request_id: String,
    pub attempt_id: String,
    pub role: crate::domain::RoleKind,
    pub candidate_hash: String,
    pub prompt: String,
    pub handoff: serde_json::Value,
    pub state: String,
}

impl ReviewDispatch {
    pub(crate) fn require_reserved(&self, db: &Connection) -> Result<()> {
        target_admission::review(db, &self.attempt_id, &self.request_id)?;
        if gate::pin(db, &self.attempt_id)?.is_some() {
            anyhow::ensure!(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM review_requests WHERE id=?1 AND attempt_id=?2
                 AND candidate_hash=?3 AND prompt_hash=?4 AND handoff_hash=?5
                 AND review_kind=CASE ?6 WHEN 'code_reviewer' THEN 'code'
                   WHEN 'plan_reviewer' THEN 'plan' WHEN 'final_verifier' THEN 'final' END
                 AND delivery_state IN ('reserved','nondelivered'))",
                    params![
                        self.request_id,
                        self.attempt_id,
                        self.candidate_hash,
                        crate::store::json_hash(&self.prompt)?,
                        crate::store::json_hash(&self.handoff)?,
                        self.role.to_string()
                    ],
                    |r| r.get::<_, bool>(0),
                )?,
                gate::Held
            );
        }
        Ok(())
    }

    pub(crate) fn invocation_prompt(&self) -> String {
        review_prompt(
            &self.prompt,
            &self.request_id,
            &self.candidate_hash,
            &self.handoff.to_string(),
        )
    }
}

fn review_prompt(prompt: &str, request: &str, hash: &str, handoff: &str) -> String {
    format!("{prompt}\n\nReview request: {request}\nCandidate hash: {hash}\nStructured handoff: {handoff}\nInclude review_request_id, review_kind, and candidate_hash in report metadata.")
}

pub(crate) fn require_review_input(
    db: &Connection,
    request: &str,
    session: &str,
    generation: &str,
    revision: i64,
) -> Result<()> {
    use anyhow::Context;
    let (prompt, hash, handoff, input): (String, String, String, String) = db
        .query_row(
            "SELECT r.prompt_text,r.candidate_hash,r.handoff_json,s.invocation_input_json
         FROM review_requests r JOIN sessions s ON s.id=?2 AND s.role_generation_id=?3
         JOIN role_generations g ON g.id=s.role_generation_id AND g.attempt_id=r.attempt_id
         WHERE r.id=?1 AND g.config_revision=?4 AND s.invocation_input_json IS NOT NULL
           AND r.prompt_text IS NOT NULL AND r.handoff_json IS NOT NULL
           AND r.review_kind=CASE g.role WHEN 'plan_reviewer' THEN 'plan'
             WHEN 'code_reviewer' THEN 'code' WHEN 'final_verifier' THEN 'final' END",
            params![request, session, generation, revision],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .context(gate::Held)?;
    let input: serde_json::Value = serde_json::from_str(&input).context(gate::Held)?;
    let expected = review_prompt(&prompt, request, &hash, &handoff);
    anyhow::ensure!(
        input["review_request_id"] == request
            && input["prompt"] == expected
            && input["prompt_hash"] == crate::store::json_hash(&expected)?,
        gate::Held
    );
    Ok(())
}

#[derive(Clone)]
pub struct ReviewService {
    store: Store,
    snapshots_root: PathBuf,
}

pub(crate) fn bind_checkout_delta(
    store: &Store,
    attempt: &str,
    manifest: &mut SnapshotManifest,
) -> Result<String> {
    let connection = store.lock()?;
    let (task,policy): (String,String)=connection.query_row("SELECT a.task_id,w.policy_json FROM attempts a JOIN workspaces w ON w.attempt_id=a.id WHERE a.id=?1",
        params![attempt], |row|Ok((row.get(0)?,row.get(1)?)))?;
    let policy: serde_json::Value = serde_json::from_str(&policy)?;
    crate::workflow::validate_workspace_checkout(&connection, &task, &policy)?;
    if crate::workspace::policy_mode(&policy)? == crate::domain::WorkspaceMode::MainCheckout {
        crate::workspace::require_checkout_environment()?;
        let baseline = policy["baseline_snapshot_id"]
            .as_str()
            .ok_or_else(|| anyhow!("Main result has no original checkout baseline"))?;
        let json: String=connection.query_row("SELECT s.manifest_json FROM snapshots s JOIN attempts original ON original.id=s.attempt_id
            JOIN attempts current ON current.task_id=original.task_id WHERE s.id=?1 AND s.kind='baseline' AND s.complete=1 AND current.id=?2",
            params![baseline,attempt], |row|row.get(0))?;
        manifest.task_changed_paths =
            crate::snapshot::task_changed_paths(&serde_json::from_str(&json)?, manifest)?;
        manifest.baseline_snapshot_id = Some(baseline.to_owned());
    } else if let Some(input) = crate::workspace::reservation::input(&connection, &task)? {
        let id = policy["baseline_snapshot_id"]
            .as_str()
            .ok_or_else(|| anyhow!("Missing selected input baseline."))?;
        if input.commit != manifest.original_base {
            bail!("The selected input commit changed.")
        }
        let baseline = crate::workspace::overlay::baseline(&connection, &task, id, &input.commit)?;
        manifest.task_changed_paths = crate::snapshot::task_changed_paths(&baseline, manifest)?;
        manifest.baseline_snapshot_id = Some(id.to_owned());
    }
    crate::store::json_hash(manifest)
}

// Queued work can inherit an accepted result or the starting files of a cancelled
// task. Rework keeps the baseline of the original attempt.
fn verify_original_handoff(
    connection: &Connection,
    task: &str,
    path: &str,
    identity: &serde_json::Value,
    current: &SnapshotManifest,
) -> Result<()> {
    let predecessor = connection
        .query_row(
            "SELECT a.id,w.path,w.policy_json,s.manifest_json,s.manifest_hash
             FROM tasks waiting JOIN tasks previous ON previous.project_id=waiting.project_id
             JOIN attempts a ON a.task_id=previous.id
             JOIN workspaces w ON w.attempt_id=a.id
             JOIN claims c ON c.attempt_id=a.id
             LEFT JOIN snapshots s ON s.complete=1 AND (
                (c.state='complete' AND s.id=a.accepted_snapshot_id AND s.attempt_id=a.id
                 AND s.manifest_hash=a.candidate_hash)
                OR (c.state='cancelled' AND s.kind='baseline'
                    AND s.id=json_extract(w.policy_json,'$.baseline_snapshot_id')
                    AND EXISTS (SELECT 1 FROM attempts origin
                                WHERE origin.id=s.attempt_id AND origin.task_id=previous.id)))
             WHERE waiting.id=?1 AND previous.id!=waiting.id
               AND ((c.state='complete' AND a.status='done' AND a.human_acceptance_at>=waiting.ready_at)
                    OR (c.state='cancelled' AND c.updated_at>=waiting.ready_at))
               AND json_extract(w.policy_json,'$.workspace_mode')='main_checkout'
             ORDER BY CASE WHEN c.state='cancelled' THEN c.updated_at ELSE a.human_acceptance_at END DESC,
                      a.rowid DESC LIMIT 1",
            [task],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((attempt, location, policy, manifest, hash)) = predecessor else {
        return Ok(());
    };
    let (Some(manifest), Some(hash)) = (manifest, hash) else {
        bail!("The previous result is unavailable. Review the original folder and queue this task again.")
    };
    let expected: SnapshotManifest = serde_json::from_str(&manifest)?;
    let policy: serde_json::Value = serde_json::from_str(&policy)?;
    if location != path
        || &policy["checkout_identity"] != identity
        || hash != hex::encode(Sha256::digest(serde_json::to_vec(&expected)?))
        || expected.repository_identity != current.repository_identity
        || expected.candidate_head != current.candidate_head
        || expected.entries != current.entries
        || connection.query_row(ACTIVE_WRITER_SQL, [&attempt], |row| row.get::<_, bool>(0))?
    {
        bail!("The original folder changed. Review the files and restore the last accepted or starting files before retrying, or cancel and queue a new task.")
    }
    Ok(())
}

impl ReviewService {
    pub fn new(store: Store, artifacts: PathBuf) -> Self {
        Self {
            store,
            snapshots_root: artifacts.join("snapshots"),
        }
    }

    fn bind_checkout_delta(
        &self,
        attempt: &str,
        manifest: &mut SnapshotManifest,
    ) -> Result<String> {
        bind_checkout_delta(&self.store, attempt, manifest)
    }

    pub(crate) fn capture_workspace_baseline(
        &self,
        attempt_id: &str,
        workspace_id: &str,
    ) -> Result<SnapshotManifest> {
        use anyhow::Context;
        let (task_id, path, repository_path, base, policy_json): (
            String,
            String,
            String,
            String,
            String,
        ) = {
            let connection = self.store.lock()?;
            let value = connection.query_row(
                "SELECT a.task_id,w.path,p.repository_path,w.base_revision,w.policy_json
                 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 JOIN claims c ON c.attempt_id=a.id AND c.repository_identity=w.repository_identity
                 WHERE w.id=?1 AND a.id=?2 AND w.state='reserved'
                   AND w.repository_identity=p.repository_identity
                   AND w.base_revision=a.base_revision AND w.base_revision=p.base_revision
                   AND a.status='workspace_reserved' AND c.state='reserved'",
                params![workspace_id, attempt_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?;
            if connection.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| {
                row.get::<_, bool>(0)
            })? {
                bail!("Stop the active writer before capturing the checkout's starting snapshot")
            }
            value
        };
        let policy: serde_json::Value = serde_json::from_str(&policy_json)?;
        if crate::workspace::policy_mode(&policy)? != crate::domain::WorkspaceMode::MainCheckout {
            bail!("Starting checkout capture requires a borrowed Main checkout reservation")
        }
        {
            let connection = self.store.lock()?;
            crate::workflow::validate_workspace_checkout(&connection, &task_id, &policy)?;
        }
        let repository = crate::workspace::inspect(Path::new(&repository_path))?;
        crate::workspace::prepare(&repository, Path::new(&path), &base, &policy)?;
        let checkout_identity = crate::workspace::checkout_identity(&repository)?;
        let snapshots_root = self
            .snapshots_root
            .parent()
            .context("snapshot artifacts parent")?
            .canonicalize()?
            .join("snapshots");
        crate::snapshot::require_artifacts_excluded(&repository.root, &snapshots_root)?;
        let snapshot_id = uuid::Uuid::new_v4().to_string();
        let (first, hash) = crate::snapshot::capture(
            &repository, Path::new(&path), &snapshots_root.join(&snapshot_id),
        ).context("Cannot preserve the checkout's starting files; resolve the unsupported snapshot input before retrying preparation")?;
        let (second, _) = crate::snapshot::capture(
            &repository,
            Path::new(&path),
            &snapshots_root.join(uuid::Uuid::new_v4().to_string()),
        )?;
        crate::snapshot::require_stable_preparation(&first, &second)?;
        if crate::workspace::checkout_identity(&crate::workspace::inspect(Path::new(&path))?)?
            != checkout_identity
        {
            bail!("The physical checkout changed during its starting capture; no files were reset or removed")
        }
        crate::snapshot::require_artifacts_excluded(&repository.root, &snapshots_root)?;
        crate::workspace::prepare(&repository, Path::new(&path), &base, &policy)?;
        if !crate::snapshot::verify_materialized(&first, Path::new(&path))? {
            bail!("The checkout changed after its starting snapshot. Finish external edits, then retry preparation; no checkout files were changed.")
        }
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        crate::workflow::validate_workspace_checkout(&transaction, &task_id, &policy)?;
        let reserved: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN attempts a ON a.id=w.attempt_id
             JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN claims c ON c.attempt_id=a.id AND c.repository_identity=w.repository_identity
             WHERE w.id=?1 AND a.id=?2 AND w.policy_json=?3 AND w.path=?4
               AND w.base_revision=?5 AND a.base_revision=?5 AND p.base_revision=?5
               AND w.repository_identity=p.repository_identity
               AND w.state='reserved' AND a.status='workspace_reserved' AND c.state='reserved')",
            params![workspace_id, attempt_id, policy_json, path, base],
            |row| row.get(0),
        )?;
        if !reserved
            || transaction.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| {
                row.get::<_, bool>(0)
            })?
        {
            bail!("Workspace or writer ownership changed while the starting snapshot was captured")
        }
        verify_original_handoff(&transaction, &task_id, &path, &checkout_identity, &first)?;
        let mut updated_policy = policy;
        updated_policy["checkout_identity"] = checkout_identity;
        if let Some(existing) = updated_policy["baseline_snapshot_id"].as_str() {
            let manifest_json: String = transaction.query_row(
                "SELECT manifest_json FROM snapshots WHERE id=?1 AND attempt_id=?2
                 AND workspace_id=?3 AND kind='baseline' AND complete=1",
                params![existing, attempt_id, workspace_id],
                |row| row.get(0),
            )?;
            let original: SnapshotManifest = serde_json::from_str(&manifest_json)?;
            crate::snapshot::require_stable_preparation(&original, &first)?;
        } else {
            transaction.execute(
                "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,
                    created_at,original_base,candidate_head,workspace_id,workspace_hash)
                 VALUES(?1,?2,'baseline',?3,?4,?5,1,?6,?7,?8,?9,?4)",
                params![snapshot_id,attempt_id,first.snapshot_base,hash,serde_json::to_string(&first)?,
                    Utc::now().to_rfc3339(),first.original_base,first.candidate_head,workspace_id],
            )?;
            updated_policy["baseline_snapshot_id"] = snapshot_id.into();
        }
        if updated_policy.to_string() != policy_json {
            if transaction.execute(
                "UPDATE workspaces SET policy_json=?1,updated_at=?2 WHERE id=?3 AND policy_json=?4 AND state='reserved'",
                params![updated_policy.to_string(),Utc::now().to_rfc3339(),workspace_id,policy_json],
            )? != 1 {
                bail!("Workspace changed before its starting snapshot could be published")
            }
        }
        transaction.commit()?;
        Ok(first)
    }

    pub fn freeze(&self, attempt_id: &str, kind: &str) -> Result<serde_json::Value> {
        if !["plan", "candidate", "checkpoint", "accepted"].contains(&kind) {
            bail!("unsupported snapshot kind")
        }
        self.freeze_with_source(attempt_id, kind, None)
    }

    pub(crate) fn freeze_checkpoint(
        &self,
        attempt_id: &str,
        expected_generation_id: &str,
    ) -> Result<serde_json::Value> {
        self.freeze_with_source(attempt_id, "checkpoint", Some(expected_generation_id))
    }

    fn freeze_with_source(
        &self,
        attempt_id: &str,
        kind: &str,
        expected_generation_id: Option<&str>,
    ) -> Result<serde_json::Value> {
        let freeze_id = self.reserve_freeze(attempt_id, kind, expected_generation_id)?;
        let result = self
            .freeze_reserved(attempt_id, kind, &freeze_id, expected_generation_id,None)
            .or_else(|error| {
                let connection = self.store.lock()?;
                connection.execute(
                    "UPDATE freeze_intents SET state='abandoned',error=?1,updated_at=?2 WHERE id=?3 AND state IN ('reserved','capturing') AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE freeze_id=?3)",
                    params![format!("{error:#}"), Utc::now().to_rfc3339(), freeze_id],
                )?;
                Err(error)
            });
        if expected_generation_id.is_some() {
            result.map_err(crate::trip::outcome_unknown)
        } else {
            result
        }
    }

    /// Captures the candidate of a Single agent run after its writer reported
    /// `result_ready` and its process group is recorded as stopped. The
    /// service snapshot, not any path or hash the agent claimed, becomes the
    /// result's immutable candidate.
    pub fn freeze_single_agent_result(&self, attempt_id: &str) -> Result<serde_json::Value> {
        {
            let connection = self.store.lock()?;
            crate::workflow::require_supported_attempt_execution(&connection, attempt_id)?;
        }
        let (freeze_id, binding_id) = {
            let mut connection = self.store.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let active_writer: bool =
                transaction.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| row.get(0))?;
            if active_writer {
                bail!("the Single agent result cannot be captured while its writer is active or unresolved")
            }
            let source: Option<(String, String)> = transaction
                .query_row(
                    "SELECT r.id,r.role_generation_id FROM workflow_result_bindings r
                     JOIN attempts a ON a.id=r.attempt_id AND a.phase='result_submitted' AND a.status='running'
                     JOIN role_generations g ON g.id=r.role_generation_id AND g.status='exited'
                     JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
                       AND s.transcript_epoch=r.transcript_epoch AND s.status='exited'
                       AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1
                     WHERE r.attempt_id=?1 AND r.state='pending_quiescence'",
                    params![attempt_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (binding_id, generation) = source.ok_or_else(|| {
                anyhow!(
                    "the Single agent result has no stopped, process-group-quiescent writer yet"
                )
            })?;
            let id = uuid::Uuid::new_v4().to_string();
            let now = Utc::now().to_rfc3339();
            transaction.execute("INSERT INTO freeze_intents(id,attempt_id,kind,source_role_generation_id,state,created_at,updated_at) VALUES(?1,?2,'candidate',?3,'capturing',?4,?4)",params![id,attempt_id,generation,now])?;
            transaction.commit()?;
            (id, binding_id)
        };
        match self.publish_single_agent_candidate(attempt_id, &freeze_id, &binding_id, None) {
            Ok(value) => Ok(value),
            Err(error) => {
                let connection = self.store.lock()?;
                connection.execute(
                    "UPDATE freeze_intents SET state='abandoned',error=?1,updated_at=?2 WHERE id=?3 AND state IN ('reserved','capturing') AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE freeze_id=?3)",
                    params![format!("{error:#}"), Utc::now().to_rfc3339(), freeze_id],
                )?;
                Err(error)
            }
        }
    }

    fn capture_review(
        &self,
        attempt: &str,
        freeze: &str,
        path: &str,
        kind: &str,
        resume: Option<&str>,
    ) -> Result<(String, SnapshotManifest, String)> {
        let saved = crate::delivery::round::draft(&*self.store.lock()?, freeze)?;
        if resume.is_some() != saved.is_some() {
            bail!("The review proposal changed. Refresh the task.")
        }
        let (id, mut manifest) = if let Some(saved) = saved {
            saved
        } else {
            let id = uuid::Uuid::new_v4().to_string();
            let destination = self.snapshots_root.join(&id);
            let (mut manifest, _) =
                crate::snapshot::capture_task(&self.store, attempt, Path::new(path), &destination)?;
            self.bind_checkout_delta(attempt, &mut manifest)?;
            crate::snapshot::write_manifest(&manifest, &destination)?;
            (id, manifest)
        };
        let destination = self.snapshots_root.join(&id);
        if kind == "candidate" {
            crate::delivery::round::seal(
                &self.store,
                attempt,
                freeze,
                &id,
                &mut manifest,
                &destination,
                resume,
            )?;
        } else if kind == "accepted" {
            crate::delivery::round::live(&self.store, attempt)?;
        }
        let hash = crate::snapshot::write_manifest(&manifest, &destination)?;
        Ok((id, manifest, hash))
    }

    pub(crate) fn resume_commit(&self, operation: &str) -> Result<()> {
        let row: Option<(String, String, Option<String>)> = self
            .store
            .lock()?
            .query_row(
                "SELECT r.freeze_id,r.attempt_id,(SELECT b.id FROM workflow_result_bindings b
                WHERE b.attempt_id=r.attempt_id AND b.state='pending_quiescence')
             FROM local_review_rounds r WHERE r.resume_id=?1 AND r.snapshot_id IS NULL",
                [operation],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((freeze, attempt, binding)) = row {
            if let Some(binding) = binding {
                self.publish_single_agent_candidate(&attempt, &freeze, &binding, Some(operation))?;
            } else {
                self.freeze_reserved(&attempt, "candidate", &freeze, None, Some(operation))?;
            }
        }
        Ok(())
    }

    fn publish_single_agent_candidate(
        &self,
        attempt_id: &str,
        freeze_id: &str,
        binding_id: &str,
        resume: Option<&str>,
    ) -> Result<serde_json::Value> {
        let workspace_path: String = self.store.lock()?.query_row(
            "SELECT path FROM workspaces WHERE attempt_id=?1",
            [attempt_id],
            |row| row.get(0),
        )?;
        let (snapshot_id, manifest, hash) =
            self.capture_review(attempt_id, freeze_id, &workspace_path, "candidate", resume)?;
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.admission_connection()?;
        let transaction = connection.transaction()?;
        crate::workspace::branch::verify_active(&transaction, attempt_id)?;
        let current: Option<(String, String, i64, String, i64, i64)> = transaction
            .query_row(
                "SELECT r.role_result_id,a.task_id,r.selected_check_revision,w.id,g.config_revision,t.version
                 FROM freeze_intents fi JOIN workflow_result_bindings r ON r.id=?2 AND r.attempt_id=fi.attempt_id
                   AND r.state='pending_quiescence' AND r.role_generation_id=fi.source_role_generation_id
                 JOIN attempts a ON a.id=fi.attempt_id AND a.phase='result_submitted' AND a.status='running'
                 JOIN tasks t ON t.id=a.task_id JOIN workspaces w ON w.attempt_id=a.id
                 JOIN role_generations g ON g.id=r.role_generation_id AND g.status='exited'
                 JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
                   AND s.transcript_epoch=r.transcript_epoch AND s.status='exited'
                   AND COALESCE(json_extract(s.exit_json,'$.process_group_quiescent'),0)=1
                 WHERE fi.id=?1 AND fi.state='capturing' AND a.base_revision=?3
                   AND w.base_revision=a.base_revision AND w.repository_identity=?4 AND w.path=?5",
                params![freeze_id, binding_id, manifest.original_base, manifest.repository_identity, workspace_path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?;
        // A retained turn started during capture would make these bytes stale.
        let active_writer: bool =
            transaction.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| row.get(0))?;
        if active_writer {
            bail!("a workspace writer became active while the Single agent result was captured")
        }
        let Some((
            result_id,
            task_id,
            check_revision,
            workspace_id,
            settings_revision,
            task_version,
        )) = current
        else {
            bail!("the Single agent result or its capture changed before publication")
        };
        let existing: Option<String> = transaction
            .query_row(
                "SELECT id FROM snapshots WHERE attempt_id=?1 AND kind='candidate' AND manifest_hash=?2",
                params![attempt_id, hash],
                |row| row.get(0),
            )
            .optional()?;
        let persisted_id = existing.unwrap_or(snapshot_id);
        let generation: String = transaction.query_row(
            "SELECT source_role_generation_id FROM freeze_intents WHERE id=?1",
            params![freeze_id],
            |row| row.get(0),
        )?;
        transaction.execute("INSERT OR IGNORE INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,source_role_generation_id,source_settings_revision,workspace_id,workspace_hash) VALUES(?1,?2,'candidate',?3,?4,?5,1,?6,?7,?8,?9,?10,?11,?4)",
            params![persisted_id,attempt_id,manifest.snapshot_base,hash,serde_json::to_string(&manifest)?,now,manifest.original_base,manifest.candidate_head,generation,settings_revision,workspace_id])?;
        let _ = crate::delivery::round::complete(
            &transaction,
            attempt_id,
            freeze_id,
            &persisted_id,
            &hash,
        )?;
        let checks_selected: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_check_selections WHERE attempt_id=?1 AND revision=?2)",
            params![attempt_id, check_revision],
            |row| row.get(0),
        )?;
        let (state, phase, reason) = if checks_selected {
            ("awaiting_checks", "awaiting_checks", "The selected checks must pass against this exact candidate before you can accept it")
        } else {
            (
                "awaiting_human",
                "awaiting_human",
                "Waiting for you to accept the result or request changes",
            )
        };
        transaction.execute(
            "UPDATE workflow_result_bindings SET snapshot_id=?1,candidate_hash=?2,state=?3,state_reason=?4,updated_at=?5
             WHERE id=?6 AND state='pending_quiescence'",
            params![persisted_id, hash, state, reason, now, binding_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET candidate_hash=?1,phase=?2,updated_at=?3 WHERE id=?4 AND phase='result_submitted'",
            params![hash, phase, now, attempt_id],
        )?;
        transaction.execute(
            "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
            params![now, result_id],
        )?;
        if !checks_selected
            && transaction.execute(
                "UPDATE tasks SET lifecycle='awaiting_review',attention='none',version=version+1,updated_at=?1
                 WHERE id=?2 AND version=?3 AND lifecycle='in_progress'",
                params![now, task_id, task_version],
            )? != 1
        {
            bail!("the task changed before the Single agent result could await review")
        }
        if transaction.execute("UPDATE freeze_intents SET state='complete',result_snapshot_id=?1,updated_at=?2 WHERE id=?3 AND state='capturing'",params![persisted_id,now,freeze_id])? != 1 {
            bail!("Single agent capture intent changed before publication")
        }
        crate::scheduler::run_controls::settle_places(&transaction)?;
        transaction.commit()?;
        drop(connection);
        crate::delivery::round::release_copy(
            &self.store,
            attempt_id,
            freeze_id,
            &self.snapshots_root,
        )?;
        Ok(serde_json::json!({
            "snapshot_id": persisted_id,
            "kind": "candidate",
            "manifest_hash": hash,
            "result_binding_id": binding_id,
            "state": state,
        }))
    }

    fn reserve_freeze(
        &self,
        attempt_id: &str,
        kind: &str,
        expected_generation_id: Option<&str>,
    ) -> Result<String> {
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active_writer: bool =
            transaction.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| row.get(0))?;
        if active_writer {
            bail!("snapshot cannot be frozen while a workspace writer is active or unresolved")
        }
        let source_generation: Option<String> = match kind {
            "plan" => crate::store::eligible_manager_plan(&transaction, attempt_id, true)?
                .map(|candidate| candidate.generation_id),
            "candidate" => crate::store::eligible_implementer_candidate(&transaction, attempt_id, true)?.map(|(_, generation, _)| generation),
            "checkpoint" => transaction.query_row("SELECT rg.id FROM role_generations rg JOIN sessions s ON s.role_generation_id=rg.id JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role='implementer' WHERE rg.attempt_id=?1 AND rg.role='implementer' AND s.status='exited' AND json_extract(s.exit_json,'$.process_group_quiescent')=1 ORDER BY rg.generation DESC LIMIT 1",params![attempt_id],|row|row.get(0)).optional()?,
            "accepted" => None,
            _ => unreachable!(),
        };
        if kind != "accepted" && source_generation.is_none() {
            bail!("snapshot kind {kind} lacks a current quiescent source generation")
        }
        if let Some(expected) = expected_generation_id {
            if expected.trim().is_empty() || source_generation.as_deref() != Some(expected) {
                bail!("The checkpoint implementer changed. Refresh and review the source again.")
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        transaction.execute("INSERT INTO freeze_intents(id,attempt_id,kind,source_role_generation_id,state,created_at,updated_at) VALUES(?1,?2,?3,?4,'capturing',?5,?5)",params![id,attempt_id,kind,source_generation,now])?;
        transaction.commit()?;
        Ok(id)
    }

    fn freeze_reserved(
        &self,
        attempt_id: &str,
        kind: &str,
        freeze_id: &str,
        expected_generation_id: Option<&str>,
        resume: Option<&str>,
    ) -> Result<serde_json::Value> {
        let (workspace_path, active_writer) = {
            let connection = self.store.lock()?;
            let workspace: String = connection.query_row(
                "SELECT path FROM workspaces WHERE attempt_id=?1",
                [attempt_id],
                |row| row.get(0),
            )?;
            let active: bool =
                connection.query_row(ACTIVE_WRITER_SQL, params![attempt_id], |row| row.get(0))?;
            (workspace, active)
        };
        if active_writer {
            bail!("snapshot cannot be frozen while a workspace writer is active or unresolved")
        }
        if kind == "plan" {
            let (result_id, generation_id, plan, base, task_version): (
                String,
                String,
                String,
                String,
                i64,
            ) = {
                let connection = self.store.lock()?;
                let candidate = crate::store::eligible_manager_plan(&connection, attempt_id, true)?
                    .ok_or_else(||anyhow!("plan freeze requires a causally current quiescent manager plan_ready result with metadata.plan"))?;
                (
                    candidate.result_id,
                    candidate.generation_id,
                    candidate.plan,
                    candidate.base_revision,
                    candidate.task_version,
                )
            };
            if plan.trim().is_empty() || plan.len() > 256 * 1024 {
                bail!("reported plan must be non-empty and at most 256 KiB")
            }
            let hash = hex::encode(Sha256::digest(plan.as_bytes()));
            let previously_rejected: bool = {
                let connection = self.store.lock()?;
                connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM review_requests
                     WHERE attempt_id=?1 AND review_kind='plan' AND delivery_state='finished'
                       AND verdict IN ('request_changes','needs_rework') AND candidate_hash=?2)",
                    params![attempt_id, hash],
                    |row| row.get(0),
                )?
            };
            if previously_rejected {
                bail!("plan freeze cannot repeat a previously rejected plan candidate")
            }
            let snapshot_id = uuid::Uuid::new_v4().to_string();
            let destination = self.snapshots_root.join(&snapshot_id);
            std::fs::create_dir_all(&destination)?;
            crate::config::atomic_write(&destination.join("plan.md"), plan.as_bytes())?;
            let now = Utc::now().to_rfc3339();
            let mut connection = self.store.lock()?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let publication_plan_hash: Option<Option<String>> = transaction
                .query_row(
                    "SELECT a.plan_hash FROM freeze_intents fi
                 JOIN role_results rr ON rr.role_generation_id=fi.source_role_generation_id
                 JOIN role_generations rg ON rg.id=rr.role_generation_id
                 JOIN attempts a ON a.id=rg.attempt_id
                 JOIN role_settings rs ON rs.effective_generation_id=rg.id AND rs.role='manager'
                 JOIN sessions s ON s.id=rr.session_id AND s.role_generation_id=rg.id
                 WHERE fi.id=?1 AND fi.attempt_id=?2 AND fi.kind='plan' AND fi.state='capturing'
                   AND rr.id=?3 AND rr.role_generation_id=?4 AND rr.outcome='plan_ready'
                   AND rr.consumed_at IS NULL AND a.phase='planning'
                   AND (a.plan_hash IS NULL OR (
                     a.plan_approved_at IS NULL AND a.candidate_hash IS NULL
                     AND a.accepted_snapshot_id IS NULL
                     AND EXISTS(SELECT 1 FROM review_requests latest_finished
                       WHERE latest_finished.id=(
                         SELECT latest.id FROM review_requests latest
                         WHERE latest.attempt_id=a.id AND latest.review_kind='plan'
                           AND latest.delivery_state='finished'
                         ORDER BY latest.rowid DESC LIMIT 1)
                       AND latest_finished.verdict IN ('request_changes','needs_rework')
                       AND latest_finished.candidate_hash=a.plan_hash
                       AND json_extract(rr.metadata_json,'$.rejected_plan_review_request_id')=latest_finished.id)))
                   AND (s.status='exited' OR (s.status='running' AND s.readiness_state='idle_candidate'))
                   AND (NOT EXISTS(SELECT 1 FROM review_requests rejected
                          WHERE rejected.attempt_id=a.id AND rejected.review_kind='plan'
                            AND rejected.delivery_state='finished'
                            AND rejected.verdict IN ('request_changes','needs_rework'))
                        OR json_extract(rr.metadata_json,'$.rejected_plan_review_request_id')=(
                          SELECT latest.id FROM review_requests latest
                          WHERE latest.attempt_id=a.id AND latest.review_kind='plan'
                            AND latest.delivery_state='finished'
                            AND latest.verdict IN ('request_changes','needs_rework')
                          ORDER BY latest.rowid DESC LIMIT 1))
                   AND NOT EXISTS(SELECT 1 FROM review_requests rejected_hash
                     WHERE rejected_hash.attempt_id=a.id AND rejected_hash.review_kind='plan'
                       AND rejected_hash.delivery_state='finished'
                       AND rejected_hash.verdict IN ('request_changes','needs_rework')
                       AND rejected_hash.candidate_hash=?5)",
                    params![freeze_id, attempt_id, result_id, generation_id, hash],
                    |row| row.get::<_, Option<String>>(0),
                )
                .optional()?;
            let Some(replaced_rejected_plan_hash) = publication_plan_hash else {
                bail!(
                    "plan freeze authority or post-rejection causal identity changed before publication"
                )
            };
            let mut manifest = serde_json::json!({"schema":1,"kind":"plan","role_result_id":result_id,"bytes":plan.len(),"hash":hash});
            if let Some(replaced) = replaced_rejected_plan_hash.as_deref() {
                manifest["replaced_rejected_plan_hash"] = serde_json::json!(replaced);
            }
            let (workspace_id, settings_revision): (String, i64) = transaction.query_row(
                "SELECT w.id,rg.config_revision FROM workspaces w JOIN role_generations rg ON rg.attempt_id=w.attempt_id WHERE w.attempt_id=?1 AND rg.id=?2",
                params![attempt_id,generation_id],
                |row| Ok((row.get(0)?,row.get(1)?)),
            )?;
            let existing:Option<String>=transaction.query_row("SELECT id FROM snapshots WHERE attempt_id=?1 AND kind='plan' AND manifest_hash=?2",params![attempt_id,hash],|row|row.get(0)).optional()?;
            let persisted_id = existing.unwrap_or(snapshot_id);
            transaction.execute("INSERT OR IGNORE INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,source_role_generation_id,source_settings_revision,workspace_id,workspace_hash) VALUES(?1,?2,'plan',?3,?4,?5,1,?6,?3,?3,?7,?8,?9,?4)",
                params![persisted_id,attempt_id,base,hash,manifest.to_string(),now,generation_id,settings_revision,workspace_id])?;
            if transaction.execute(
                "UPDATE attempts SET plan_hash=?1,updated_at=?2
                 WHERE id=?3 AND phase='planning' AND plan_hash IS ?4
                   AND (?4 IS NULL OR (plan_approved_at IS NULL AND candidate_hash IS NULL
                     AND accepted_snapshot_id IS NULL))",
                params![hash, now, attempt_id, replaced_rejected_plan_hash],
            )? != 1
            {
                bail!("plan freeze attempt changed before publication")
            }
            if transaction.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
                params![now, result_id],
            )? != 1
            {
                bail!("plan freeze result changed before publication")
            }
            crate::store::task_reports::publish(&transaction, attempt_id, &result_id, &hash)?;
            transaction.execute("UPDATE controls SET state='superseded',updated_at=?1 WHERE attempt_id=?2 AND kind='transition_proposal' AND state='proposed'",params![now,attempt_id])?;
            let proposal_id = uuid::Uuid::new_v4().to_string();
            let proposal = serde_json::json!({"phase":"plan_review","evidence":["current manager plan_ready result frozen by service"],"source_phase":"planning","plan_hash":hash.clone(),"candidate_hash":null,"role_generation_id":generation_id.clone(),"expected_task_version":task_version});
            transaction.execute("INSERT INTO controls(id,attempt_id,role_generation_id,kind,state,expected_version,payload_json,created_at,updated_at) VALUES(?1,?2,?3,'transition_proposal','proposed',?4,?5,?6,?6)",params![proposal_id,attempt_id,generation_id,task_version,proposal.to_string(),now])?;
            if transaction.execute("UPDATE freeze_intents SET state='complete',result_snapshot_id=?1,updated_at=?2 WHERE id=?3 AND state='capturing'",params![persisted_id,now,freeze_id])? != 1 {
                bail!("plan freeze intent changed before publication")
            }
            transaction.commit()?;
            return Ok(
                serde_json::json!({"snapshot_id":persisted_id,"kind":"plan","manifest_hash":hash,"manifest":manifest}),
            );
        }
        if kind != "checkpoint" {
            let connection = self.store.lock()?;
            let authorized: bool = if kind == "candidate" {
                crate::store::eligible_implementer_candidate(&connection, attempt_id, true)?
                    .is_some()
            } else {
                connection.query_row("SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id WHERE a.id=?1 AND r.review_kind='final' AND r.candidate_hash=a.candidate_hash AND r.verdict='approved' AND r.delivery_state='finished')",params![attempt_id],|row|row.get(0))?
            };
            if !authorized {
                bail!("snapshot kind {kind} lacks its authenticated quiescent role/review gate")
            }
        }
        let (snapshot_id, manifest, hash) =
            self.capture_review(attempt_id, freeze_id, &workspace_path, kind, resume)?;
        // The frozen files alone cannot show a staged-only change. Keep this
        // observation per freeze, even when identical manifests are reused.
        let legacy_index = if kind == "candidate"
            && !crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)?
        {
            crate::workspace::index_matches_base(
                Path::new(&workspace_path),
                &manifest.original_base,
            )
            .ok()
        } else {
            None
        };
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.admission_connection()?;
        let read = connection.transaction()?;
        let workspace = crate::workspace::admission::Inspected::read(&read, attempt_id)?;
        read.commit()?;
        let transaction = workspace.write(&mut connection)?;
        let existing: Option<String> = transaction
            .query_row(
                "SELECT id FROM snapshots WHERE attempt_id=?1 AND kind=?2 AND manifest_hash=?3",
                params![attempt_id, kind, hash],
                |row| row.get(0),
            )
            .optional()?;
        let persisted_id = existing.unwrap_or(snapshot_id);
        let (original_base, workspace_id, source_generation, settings_revision): (
            String,
            String,
            Option<String>,
            Option<i64>,
        ) = transaction.query_row(
            "SELECT a.base_revision,w.id,fi.source_role_generation_id,rg.config_revision
             FROM freeze_intents fi JOIN attempts a ON a.id=fi.attempt_id
             JOIN workspaces w ON w.attempt_id=a.id AND w.base_revision=a.base_revision
             LEFT JOIN role_generations rg ON rg.id=fi.source_role_generation_id
             WHERE fi.id=?1 AND fi.state='capturing' AND a.base_revision=?2
               AND w.repository_identity=?3 AND w.path=?4",
            params![
                freeze_id,
                manifest.original_base,
                manifest.repository_identity,
                workspace_path
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        transaction.execute("INSERT OR IGNORE INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at,original_base,candidate_head,source_role_generation_id,source_settings_revision,workspace_id,workspace_hash) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8,?9,?10,?11,?12,?5)",
            params![persisted_id,attempt_id,kind,manifest.snapshot_base,hash,serde_json::to_string(&manifest)?,now,original_base,manifest.candidate_head,source_generation,settings_revision,workspace_id])?;
        if kind == "accepted" {
            let reviewed: Option<String> = transaction.query_row(
                "SELECT candidate_hash FROM attempts WHERE id=?1",
                params![attempt_id],
                |row| row.get(0),
            )?;
            if reviewed.as_deref() != Some(hash.as_str()) {
                bail!("live workspace bytes drifted from the reviewed candidate")
            }
            transaction.execute(
                "UPDATE attempts SET accepted_snapshot_id=?1,updated_at=?2 WHERE id=?3",
                params![persisted_id, now, attempt_id],
            )?;
        } else if kind == "candidate" {
            let index_matches_base = crate::delivery::round::complete(
                &transaction,
                attempt_id,
                freeze_id,
                &persisted_id,
                &hash,
            )?
            .or(legacy_index);
            let (result_id, _, _) =
                crate::store::eligible_implementer_candidate(&transaction, attempt_id, true)?
                    .ok_or_else(|| anyhow!("candidate source changed before publication"))?;
            if transaction.execute(
                "UPDATE role_results SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL",
                params![now, result_id],
            )? != 1
            {
                bail!("candidate result changed before publication")
            }
            crate::store::task_reports::publish(&transaction, attempt_id, &result_id, &hash)?;
            transaction.execute(
                "UPDATE attempts SET candidate_hash=?1,updated_at=?2 WHERE id=?3",
                params![hash, now, attempt_id],
            )?;
            let evidence = serde_json::json!({
                "attempt_id":attempt_id, "snapshot_id":persisted_id, "freeze_id":freeze_id,
                "candidate_hash":hash, "base_revision":original_base,
                "comparison":"Git index paths, blob IDs and modes against the attempt base at capture",
                "matches_base":index_matches_base,
                "status":match index_matches_base {
                    Some(true) => "unchanged", Some(false) => "changed", None => "unavailable"
                }
            });
            transaction.execute(
                "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
                 VALUES(?1,?2,'service','candidate.index.compared','freeze',?2,?3,?4)",
                params![uuid::Uuid::new_v4().to_string(),freeze_id,evidence.to_string(),now],
            )?;
        }
        if transaction.execute(
            "UPDATE freeze_intents SET state='complete',result_snapshot_id=?1,updated_at=?2
             WHERE id=?3 AND state='capturing'",
            params![persisted_id, now, freeze_id],
        )? != 1
        {
            bail!("freeze intent changed before snapshot publication")
        }
        if let Some(expected) = expected_generation_id {
            let result = Self::checkpoint_result(
                &transaction,
                freeze_id,
                &persisted_id,
                &hash,
                attempt_id,
                expected,
            )?;
            transaction.commit()?;
            return Ok(result);
        }
        transaction.commit()?;
        drop(connection);
        if kind == "candidate" {
            crate::delivery::round::release_copy(
                &self.store,
                attempt_id,
                freeze_id,
                &self.snapshots_root,
            )?;
        }
        Ok(
            serde_json::json!({"snapshot_id":persisted_id,"kind":kind,"manifest_hash":hash,"manifest":manifest}),
        )
    }

    fn checkpoint_result(
        connection: &Connection,
        freeze_id: &str,
        snapshot_id: &str,
        manifest_hash: &str,
        attempt_id: &str,
        expected_generation_id: &str,
    ) -> Result<serde_json::Value> {
        // Snapshot deduplication keys omit the source generation.
        let bound: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM freeze_intents f
             JOIN snapshots s ON s.id=f.result_snapshot_id AND s.attempt_id=f.attempt_id
               AND s.kind=f.kind AND s.source_role_generation_id=f.source_role_generation_id
             WHERE f.id=?1 AND f.state='complete' AND s.complete=1 AND s.kind='checkpoint'
               AND s.id=?2 AND s.manifest_hash=?3 AND s.attempt_id=?4
               AND s.source_role_generation_id=?5)",
            params![
                freeze_id,
                snapshot_id,
                manifest_hash,
                attempt_id,
                expected_generation_id
            ],
            |row| row.get(0),
        )?;
        if !bound {
            bail!("The stored checkpoint does not match the reviewed implementer and attempt")
        }
        Ok(serde_json::json!({
            "snapshot_id":snapshot_id, "manifest_hash":manifest_hash, "kind":"checkpoint",
            "attempt_id":attempt_id, "source_role_generation_id":expected_generation_id,
        }))
    }

    fn exception_snapshot(&self, snapshot_id: &str) -> Result<bool> {
        let db = self.store.lock()?;
        if !crate::workflow::progression::installed(&db)? {
            return Ok(false);
        }
        Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM trip_progression_decisions d
            JOIN attempts a ON a.id=d.attempt_id AND a.accepted_snapshot_id=?1
            WHERE d.action='accept' AND json_extract(d.detail_json,'$.effect.accepted_snapshot_id')=?1)",
            [snapshot_id],|r|r.get(0))?)
    }

    pub(crate) fn exception_live_drift(&self, snapshot_id: &str) -> Result<Option<bool>> {
        if !self.exception_snapshot(snapshot_id)? {
            return Ok(None);
        }
        let (raw,path): (String,String) = self.store.lock()?.query_row(
            "SELECT s.manifest_json,w.path FROM snapshots s JOIN workspaces w ON w.id=s.workspace_id
             WHERE s.id=?1",[snapshot_id],|r|Ok((r.get(0)?,r.get(1)?)))?;
        Ok(
            crate::snapshot::verify_materialized(&serde_json::from_str(&raw)?, Path::new(&path))
                .ok()
                .map(|same| !same),
        )
    }

    pub fn verify(&self, snapshot_id: &str) -> Result<bool> {
        Ok(self.verify_with_missing_files(snapshot_id)?.0)
    }

    pub(crate) fn verify_with_missing_files(
        &self,
        snapshot_id: &str,
    ) -> Result<(bool, Vec<String>)> {
        let (kind, manifest_hash, manifest_json, workspace_path, attempt): (
            String,
            String,
            String,
            String,
            String,
        ) = {
            let connection = self.store.lock()?;
            connection.query_row("SELECT s.kind,s.manifest_hash,s.manifest_json,w.path,s.attempt_id FROM snapshots s JOIN workspaces w ON w.attempt_id=s.attempt_id WHERE s.id=?1",params![snapshot_id],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?
        };
        if kind == "plan" {
            let bytes = std::fs::read(self.snapshots_root.join(snapshot_id).join("plan.md"))?;
            return Ok((hex::encode(Sha256::digest(bytes)) == manifest_hash, vec![]));
        }
        let expected: SnapshotManifest = serde_json::from_str(&manifest_json)?;
        if kind == "accepted" && self.exception_snapshot(snapshot_id)? {
            crate::snapshot::verify_saved(
                &expected,
                &manifest_hash,
                &self.snapshots_root.join(snapshot_id),
                None,
            )?;
            return Ok((true, vec![]));
        }
        let temp = self
            .snapshots_root
            .join(format!("verify-{}", uuid::Uuid::new_v4()));
        let (mut observed, _) = crate::snapshot::capture_task(
            &self.store,
            &attempt,
            Path::new(&workspace_path),
            &temp,
        )?;
        if expected.baseline_snapshot_id.is_some() {
            self.bind_checkout_delta(&attempt, &mut observed)?;
        }
        std::fs::remove_dir_all(temp)?;
        let verified = serde_json::to_vec(&expected)? == serde_json::to_vec(&observed)?;
        if verified || kind != "checkpoint" {
            return Ok((verified, vec![]));
        }
        let present = observed
            .entries
            .iter()
            .filter(|file| !file.deleted)
            .map(|file| file.path.as_str())
            .collect::<std::collections::HashSet<_>>();
        let missing = expected
            .entries
            .iter()
            .filter(|file| !file.deleted && !present.contains(file.path.as_str()))
            .take(20)
            .map(|file| file.path.clone())
            .collect();
        Ok((false, missing))
    }

    pub fn materialize_rework(&self, snapshot_id: &str, destination: &Path) -> Result<()> {
        let (manifest_json, repository_path, base, head, task): (
            String,
            String,
            String,
            String,
            String,
        ) = {
            let connection = self.store.lock()?;
            connection
                .query_row(
                    "SELECT s.manifest_json,p.repository_path,a.base_revision,s.snapshot_base,a.task_id
                 FROM snapshots s JOIN attempts a ON a.id=s.attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 WHERE s.id=?1 AND s.complete=1 AND s.kind IN ('accepted','candidate')",
                    [snapshot_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?,row.get(4)?)),
                )
                .optional()?
                .ok_or_else(|| anyhow!("unknown rework snapshot"))?
        };
        let manifest: SnapshotManifest = serde_json::from_str(&manifest_json)?;
        let repository = crate::workspace::inspect_for_registration(Path::new(&repository_path))?;
        let revisions_match = match manifest.schema {
            1 => base == head,
            2 => manifest.original_base == base && manifest.candidate_head == head,
            _ => false,
        };
        if manifest.repository_identity != repository.identity
            || manifest.snapshot_base != head
            || !revisions_match
            || !crate::workspace::is_ancestor(&repository, &base, &head)?
        {
            bail!("The rework snapshot does not descend from the reserved commit.")
        }
        let reader = self.store.independent_reader()?;
        let selected = crate::workspace::reservation::input(&*reader.lock()?, &task)?;
        if let Some(input) = selected {
            let id = manifest
                .baseline_snapshot_id
                .as_deref()
                .ok_or_else(|| anyhow!("Missing selected input."))?;
            let baseline =
                crate::workspace::overlay::baseline(&*reader.lock()?, &task, id, &input.commit)?;
            if input.commit != base
                || uuid::Uuid::parse_str(id)?.to_string() != id
                || crate::snapshot::task_changed_paths(&baseline, &manifest)?
                    != manifest.task_changed_paths
            {
                bail!("The rework input or reviewed changes differ from the saved selection.")
            }
            crate::snapshot::verify_saved(
                &baseline,
                &crate::store::json_hash(&baseline)?,
                &self.snapshots_root.join(id),
                None,
            )?;
        }
        crate::workspace::create_detached_worktree(&repository, destination, &head)?;
        crate::snapshot::materialize(
            &manifest,
            &self.snapshots_root.join(snapshot_id),
            destination,
        )
    }

    pub fn verify_materialized(&self, snapshot_id: &str, destination: &Path) -> Result<bool> {
        let manifest_json: String = {
            let connection = self.store.lock()?;
            connection.query_row("SELECT manifest_json FROM snapshots WHERE id=?1 AND kind='accepted' AND complete=1",params![snapshot_id],|row|row.get(0))?
        };
        let manifest: SnapshotManifest = serde_json::from_str(&manifest_json)?;
        crate::snapshot::verify_materialized(&manifest, destination)
    }

    /// Verifies a rework child's workspace against its intent's source. An
    /// accepted source keeps the accepted-snapshot verification above. A
    /// candidate source verifies only as the exact reviewed candidate recorded
    /// by one terminal replan of the intent's parent; it never gains accepted
    /// authority. A published Single agent result keeps its accepted candidate.
    pub fn verify_rework_source(&self, intent_id: &str, destination: &Path) -> Result<bool> {
        use crate::workflow::target_admission::{
            rework_authority, ReworkAuthority, PUBLICATION_CHANGED,
        };
        let (snapshot_id, kind, terminal_manifest): (String, String, Option<String>) = {
            let connection = self.store.lock()?;
            connection.query_row(
                "SELECT s.id,s.kind,
                   (SELECT source.manifest_json FROM attempts child
                    JOIN snapshots source ON source.id=ri.snapshot_id
                      AND source.attempt_id=ri.parent_attempt_id
                      AND source.kind='candidate' AND source.complete=1
                    JOIN audit_events provenance
                      ON provenance.event_code='rework.terminal_replan.created'
                      AND provenance.entity_id=child.id
                      AND json_extract(provenance.detail_json,'$.intent_id')=ri.id
                      AND json_extract(provenance.detail_json,'$.source_snapshot_id')=source.id
                      AND json_extract(provenance.detail_json,'$.candidate_hash')=source.manifest_hash
                    JOIN review_requests terminal
                      ON terminal.id=json_extract(provenance.detail_json,'$.terminal_review.review_request_id')
                      AND terminal.attempt_id=ri.parent_attempt_id
                      AND terminal.review_kind IN ('code','final')
                      AND terminal.delivery_state='finished'
                      AND (terminal.verdict IN ('request_changes','needs_rework')
                        OR (terminal.verdict='approved' AND terminal.review_kind='code'
                          AND json_extract(provenance.detail_json,'$.missing_required_checks')=1))
                      AND terminal.candidate_hash=source.manifest_hash
                    JOIN role_results result
                      ON result.id=json_extract(provenance.detail_json,'$.terminal_review.role_result_id')
                      AND result.consumed_at IS NOT NULL AND result.outcome=terminal.verdict
                      AND result.role_generation_id=terminal.role_generation_id
                      AND result.session_id=terminal.session_id
                      AND json_extract(result.metadata_json,'$.review_request_id')=terminal.id
                    WHERE child.id=ri.new_attempt_id
                      AND child.parent_attempt_id=ri.parent_attempt_id
                      AND child.accepted_snapshot_id IS NULL AND ri.carry_plan_approval=0
                      AND (SELECT COUNT(*) FROM audit_events other
                           WHERE other.event_code='rework.terminal_replan.created'
                             AND other.entity_id=child.id)=1
                      AND (SELECT COUNT(*) FROM role_results other
                           WHERE json_extract(other.metadata_json,'$.review_request_id')=terminal.id)=1)
                 FROM rework_intents ri JOIN snapshots s ON s.id=ri.snapshot_id WHERE ri.id=?1",
                params![intent_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
        };
        if kind == "accepted" {
            return self.verify_materialized(&snapshot_id, destination);
        }
        let single_agent_manifest: Option<String> = {
            let connection = self.store.lock()?;
            connection
                .query_row(
                    "SELECT s.manifest_json FROM rework_intents ri
                     JOIN snapshots s ON s.id=ri.snapshot_id AND s.attempt_id=ri.parent_attempt_id
                       AND s.kind='candidate' AND s.complete=1
                     JOIN workflow_result_bindings r ON r.snapshot_id=s.id AND r.attempt_id=ri.parent_attempt_id
                       AND r.state='changes_requested' AND r.candidate_hash=s.manifest_hash
                     JOIN workflow_result_acceptances d ON d.result_binding_id=r.id
                       AND d.decision='changes_requested' AND d.child_attempt_id=ri.new_attempt_id
                     WHERE ri.id=?1",
                    params![intent_id],
                    |row| row.get(0),
                )
                .optional()?
        };
        let human_source: Option<String> = {
            let db = self.store.lock()?;
            db.query_row(
                "SELECT s.manifest_json FROM rework_intents ri
                 JOIN trip_progression_decisions d ON d.operation_id=ri.operation_id
                   AND d.attempt_id=ri.parent_attempt_id AND d.action='replan'
                   AND json_extract(d.detail_json,'$.effect.child_attempt_id')=ri.new_attempt_id
                   AND json_extract(d.detail_json,'$.effect.intent_id')=ri.id
                 JOIN snapshots s ON s.id=ri.snapshot_id AND s.attempt_id=ri.parent_attempt_id
                   AND s.kind='candidate' AND s.complete=1
                   AND s.id=json_extract(d.detail_json,'$.candidate.snapshot_id')
                   AND s.manifest_hash=json_extract(d.detail_json,'$.candidate.manifest_hash')
                 JOIN attempts child ON child.id=ri.new_attempt_id AND child.task_id=d.task_id
                   AND child.parent_attempt_id=ri.parent_attempt_id AND child.accepted_snapshot_id IS NULL
                 WHERE ri.id=?1 AND ri.carry_plan_approval=0",[intent_id],|r|r.get(0),
            ).optional()?
        };
        let published_source: Option<String> = {
            let db = self.store.lock()?;
            let (child, manifest): (String, String) = db.query_row(
                "SELECT ri.new_attempt_id,s.manifest_json FROM rework_intents ri
                 JOIN snapshots s ON s.id=ri.snapshot_id WHERE ri.id=?1",
                [intent_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            match rework_authority(&db, &child)? {
                ReworkAuthority::Ordinary => None,
                ReworkAuthority::Current => Some(manifest),
                ReworkAuthority::Changed => bail!(PUBLICATION_CHANGED),
            }
        };
        let manifest_json = single_agent_manifest
            .or(terminal_manifest)
            .or(human_source)
            .or(published_source)
            .ok_or_else(|| {
                anyhow!("the rework source is not the exact rejected candidate of a recorded terminal replan")
            })?;
        let manifest: SnapshotManifest = serde_json::from_str(&manifest_json)?;
        crate::snapshot::verify_materialized(&manifest, destination)
    }

    pub fn reserve_request(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
    ) -> Result<ReviewDispatch> {
        self.reserve_request_inner(attempt_id, kind, prompt, handoff, false)
    }

    pub(crate) fn reserve_switch_request(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
    ) -> Result<ReviewDispatch> {
        self.reserve_request_inner(attempt_id, kind, prompt, handoff, true)
    }

    fn reserve_request_inner(
        &self,
        attempt_id: &str,
        kind: &str,
        prompt: &str,
        handoff: serde_json::Value,
        switch_dispatch: bool,
    ) -> Result<ReviewDispatch> {
        let role = match kind {
            "plan" => crate::domain::RoleKind::PlanReviewer,
            "code" => crate::domain::RoleKind::CodeReviewer,
            "final" => crate::domain::RoleKind::FinalReviewer,
            _ => bail!("invalid review kind"),
        };
        if prompt.trim().is_empty()
            || prompt.len() > 256 * 1024
            || !handoff.is_object()
            || serde_json::to_vec(&handoff)?.len() > 256 * 1024
        {
            bail!("review prompt and structured handoff are required")
        }
        if kind != "plan" {
            crate::delivery::round::live(&self.store, attempt_id)?;
        }
        let step = match kind {
            "code" => Step::CodeReview,
            "final" => Step::FinalReview,
            _ => Step::InitialWork,
        };
        // Existing deliveries must remain readable even if inspection fails.
        let active = self.store.lock()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND review_kind=?2
             AND delivery_state IN ('reserved','launching','delivered','ambiguous'))",
            params![attempt_id, kind],
            |r| r.get::<_, bool>(0),
        )?;
        let mut permit = if active {
            None
        } else {
            gate::prepare(&self.store, attempt_id, step)?
        };
        let inspected = if permit.is_some() {
            crate::trip::ReviewerInspection::read(&self.store, attempt_id, role)?
        } else {
            None
        };
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if kind != "plan" {
            crate::delivery::round::require(&transaction, attempt_id)?;
        }
        if switch_dispatch {
            crate::store::require_switch_dispatch_unpaused(&transaction, attempt_id)?;
        }
        if let Some(request) = replacement::pending(&transaction, attempt_id, kind)? {
            if switch_dispatch || request.handoff != handoff || request.prompt != prompt {
                bail!("The replacement must use the exact saved review handoff.")
            }
            return Ok(request);
        }
        let candidate:Option<String>=transaction.query_row("SELECT CASE WHEN ?1='plan' THEN plan_hash ELSE candidate_hash END FROM attempts WHERE id=?2",params![kind,attempt_id],|row|row.get(0))?;
        let candidate = candidate.ok_or_else(|| anyhow!("review candidate is not frozen"))?;
        let existing=transaction.query_row(
            "SELECT id,prompt_hash,handoff_hash,delivery_state,prompt_text,handoff_json FROM review_requests WHERE attempt_id=?1 AND review_kind=?2 AND delivery_state IN ('reserved','launching','delivered','ambiguous')",
            params![attempt_id,kind],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,Option<String>>(5)?))).optional()?;
        // Decided before any reviewer binding can change: in the final repair
        // round a code review runs only as the receipt's dedicated recheck,
        // including one that is already launching, delivered or ambiguous.
        let mut retained_recheck = false;
        if kind == "code" {
            if switch_dispatch
                && transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=?1)",
                    [attempt_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                bail!("A dedicated recheck cannot switch reviewers.")
            }
            match final_repair_code_review_binding(
                &transaction,
                Some(&self.store.compatibility_bundles),
                attempt_id,
                existing
                    .as_ref()
                    .map(|request| (request.0.as_str(), request.3 != "reserved")),
            )? {
                RecheckBinding::Held(reason) => {
                    let released = hold_final_repair_recheck(
                        &transaction,
                        attempt_id,
                        &reason,
                        &Utc::now().to_rfc3339(),
                    )?;
                    transaction.commit()?;
                    if let Some(request_id) = released {
                        return Err(ReleasedRecheck { request_id, reason }.into());
                    }
                    bail!("final-repair recheck held: {reason}")
                }
                RecheckBinding::Retained => retained_recheck = true,
                RecheckBinding::Ordinary => {}
            }
        }
        if existing.is_none() {
            anyhow::ensure!(!active, gate::Held);
            if let Some(proof) = &permit {
                use anyhow::Context;
                proof
                    .recheck(&transaction, attempt_id, step)
                    .context(gate::Held)?;
                if kind == "plan"
                    && gate::latest_relevant(&transaction, attempt_id, Some("plan"))?.is_some()
                {
                    gate::ordinary(&transaction, attempt_id, Step::FreshWork)?;
                }
            }
        }
        // Before a reviewer session exists for this request, the reviewer
        // moves to its newest activated profile; a request is never launched
        // for reviewer settings that were replaced. The dedicated recheck
        // keeps its receipt's retained reviewer instead.
        if !retained_recheck
            && existing
                .as_ref()
                .is_none_or(|request| request.3 == "reserved")
        {
            let now = Utc::now().to_rfc3339();
            let boundary = if let Some(proof) = permit.as_mut().filter(|_| existing.is_none()) {
                proof.materialize_reviewer(
                    &transaction,
                    &self.store.compatibility_bundles,
                    inspected,
                    &now,
                )?
            } else {
                crate::trip::materialize_read_only_profile(
                    &transaction,
                    &self.store.compatibility_bundles,
                    attempt_id,
                    role,
                    &now,
                )?
            };
            if let crate::trip::ReadOnlyProfileBoundary::Pending { message, .. } = boundary {
                bail!("reviewer profile change pending: {message}")
            }
        }
        if let Some((id, stored_prompt, stored_handoff, state, prompt_text, handoff_json)) =
            existing
        {
            if stored_prompt != crate::store::json_hash(&prompt)?
                || stored_handoff != crate::store::json_hash(&handoff)?
            {
                bail!("active review request must resume with identical prompt and handoff")
            }
            transaction.commit()?;
            return Ok(ReviewDispatch {
                request_id: id,
                attempt_id: attempt_id.into(),
                role,
                candidate_hash: candidate,
                prompt: prompt_text.unwrap_or_else(|| prompt.into()),
                handoff: handoff_json
                    .map(|value| serde_json::from_str(&value))
                    .transpose()?
                    .unwrap_or(handoff),
                state,
            });
        }
        if !crate::workflow::progression::has_capacity(&transaction, attempt_id, 1)? {
            let now = Utc::now().to_rfc3339();
            transaction.execute(
                "UPDATE tasks SET attention='needs_review_budget',version=version+1,updated_at=?1
                WHERE id=(SELECT task_id FROM attempts WHERE id=?2) AND attention='none'",
                params![now, attempt_id],
            )?;
            transaction.commit()?;
            bail!(
                "The task review limit is exhausted. Increase the limit or decide how to proceed."
            )
        }
        if kind == "code" {
            let now = Utc::now().to_rfc3339();
            match final_repair_recheck_lane(
                &transaction,
                attempt_id,
                &candidate,
                prompt,
                &handoff,
                &now,
            )? {
                RecheckLane::Ordinary => {}
                RecheckLane::Dispatch(request_id, state) => {
                    target_admission::bind_review(&transaction, attempt_id, &request_id, permit)?;
                    transaction.commit()?;
                    return Ok(ReviewDispatch {
                        request_id,
                        attempt_id: attempt_id.into(),
                        role,
                        candidate_hash: candidate,
                        prompt: prompt.into(),
                        handoff,
                        state,
                    });
                }
                RecheckLane::Closed => {
                    transaction.commit()?;
                    bail!("the final-repair recheck ended without a verdict; the attempt has no further code review")
                }
            }
        }
        if !review_available(&transaction, attempt_id, kind)? {
            let now = Utc::now().to_rfc3339();
            transaction.execute("UPDATE tasks SET attention='needs_review_budget',version=version+1,updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt_id])?;
            transaction.execute(
                "UPDATE attempts SET status='needs_input',updated_at=?1 WHERE id=?2",
                params![now, attempt_id],
            )?;
            transaction.commit()?;
            bail!("review budget exhausted")
        }
        let id = insert_review_request(
            &transaction,
            attempt_id,
            kind,
            &candidate,
            prompt,
            &handoff,
            &Utc::now().to_rfc3339(),
        )?;
        target_admission::bind_review(&transaction, attempt_id, &id, permit)?;
        transaction.commit()?;
        Ok(ReviewDispatch {
            request_id: id,
            attempt_id: attempt_id.into(),
            role,
            candidate_hash: candidate,
            prompt: prompt.into(),
            handoff,
            state: "reserved".into(),
        })
    }

    pub fn bind_delivery(
        &self,
        request_id: &str,
        session_id: &str,
        generation_id: &str,
        settings_revision: i64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempt,kind,spent):(String,String,Option<String>)=transaction.query_row("SELECT attempt_id,review_kind,budget_spent_at FROM review_requests WHERE id=?1 AND delivery_state='launching' AND role_generation_id=?2 AND session_id=?3 AND settings_revision=?4",params![request_id,generation_id,session_id,settings_revision],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?;
        transaction.execute("UPDATE review_requests SET delivery_state='delivered',budget_spent_at=COALESCE(budget_spent_at,?1),updated_at=?1 WHERE id=?2 AND delivery_state='launching'",params![now,request_id])?;
        if final_repair_recheck_request(&transaction, request_id)? {
            spend_final_repair_recheck(&transaction, request_id, &now)?;
        } else if spent.is_none() {
            transaction.execute(
                "UPDATE review_budgets SET spent=spent+1 WHERE attempt_id=?1 AND review_kind=?2",
                params![attempt, kind],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub fn bind_launch_intent(
        &self,
        request_id: &str,
        session_id: &str,
        generation_id: &str,
        settings_revision: i64,
    ) -> Result<()> {
        let mut db = self.store.lock()?;
        let connection = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt: String = connection
            .query_row(
                "SELECT attempt_id FROM review_requests WHERE id=?1",
                [request_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(gate::Held)?;
        target_admission::review(&connection, &attempt, request_id)?;
        if gate::pin(&connection, &attempt)?.is_some() {
            require_review_input(
                &connection,
                request_id,
                session_id,
                generation_id,
                settings_revision,
            )?;
        }
        let now = Utc::now().to_rfc3339();
        if final_repair_recheck_request(&connection, request_id)? {
            bail!("A dedicated recheck must resume the retained reviewer through native dispatch.")
        }
        if connection.query_row(
            "SELECT replacement_of IS NOT NULL FROM review_requests WHERE id=?1",
            [request_id],
            |row| row.get::<_, bool>(0),
        )? {
            replacement::bind(
                &connection,
                &self.store.compatibility_bundles,
                request_id,
                session_id,
                generation_id,
                settings_revision,
                &now,
            )?;
        }
        // Lineage guard: the launch must use the reviewer settings the attempt
        // is bound to now, not a revision replaced after the request was made.
        let changed = connection.execute(
            "UPDATE review_requests SET role_generation_id=?1,session_id=?2,settings_revision=?3,
               delivery_state='launching',ambiguity_state='none',updated_at=?4
             WHERE id=?5 AND delivery_state IN ('reserved','nondelivered')
               AND (delivery_state='reserved' OR ambiguity_state='proven_nondelivery')
               AND budget_spent_at IS NULL
               AND NOT EXISTS(SELECT 1 FROM review_requests newer
                 WHERE newer.attempt_id=review_requests.attempt_id AND newer.review_kind=review_requests.review_kind
                   AND newer.rowid>review_requests.rowid)
               AND NOT EXISTS(SELECT 1 FROM trip_attempt_profiles ap
                 WHERE ap.attempt_id=review_requests.attempt_id
                   AND ap.role=CASE review_requests.review_kind WHEN 'plan' THEN 'plan_reviewer'
                     WHEN 'code' THEN 'code_reviewer' WHEN 'final' THEN 'final_verifier' END
                   AND ap.settings_revision!=?3)",
            params![generation_id,session_id,settings_revision,now,request_id],
        )?;
        if changed != 1 {
            bail!("review request is not available for this launch intent")
        }
        connection.commit()?;
        Ok(())
    }

    pub fn mark_delivery_failure(
        &self,
        request_id: &str,
        session_id: Option<&str>,
        ambiguous: bool,
        reason: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (attempt, kind, candidate, spent_at, initial, extension, spent_before): (
            String,
            String,
            String,
            Option<String>,
            i64,
            i64,
            i64,
        ) = transaction.query_row(
            "SELECT r.attempt_id,r.review_kind,r.candidate_hash,r.budget_spent_at,
                    b.initial_allowance,b.extension_allowance,b.spent
             FROM review_requests r JOIN review_budgets b
               ON b.attempt_id=r.attempt_id AND b.review_kind=r.review_kind
             WHERE r.id=?1",
            params![request_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )?;
        let (state, bound_session): (String, Option<String>) = transaction.query_row(
            "SELECT delivery_state,session_id FROM review_requests WHERE id=?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let (Some(bound), Some(supplied)) = (bound_session.as_deref(), session_id) {
            if bound != supplied {
                bail!("This review belongs to a different session. Check the request status.")
            }
        }
        let session_id = session_id.or(bound_session.as_deref());
        if (ambiguous && state == "ambiguous") || (!ambiguous && state == "nondelivered") {
            return Ok(());
        }
        if !matches!(state.as_str(), "reserved" | "launching" | "delivered")
            || (!ambiguous && spent_at.is_some())
        {
            bail!("This delivery is settled or requires recovery. Check the request status.")
        }
        let recheck = final_repair_recheck_request(&transaction, request_id)?;
        if ambiguous && recheck {
            spend_final_repair_recheck(&transaction, request_id, &now)?;
        } else if ambiguous && spent_at.is_none() {
            transaction.execute(
                "UPDATE review_budgets SET spent=spent+1 WHERE attempt_id=?1 AND review_kind=?2",
                params![attempt, kind],
            )?;
        }
        transaction.execute("UPDATE review_requests SET session_id=COALESCE(?1,session_id),delivery_state=?2,ambiguity_state=?3,budget_spent_at=CASE WHEN ?4 THEN COALESCE(budget_spent_at,?5) ELSE budget_spent_at END,feedback=?6,updated_at=?5 WHERE id=?7",
            params![session_id,if ambiguous{"ambiguous"}else{"nondelivered"},if ambiguous{"delivery_unknown"}else{"proven_nondelivery"},ambiguous,now,reason,request_id])?;
        if ambiguous {
            let (spent_after, budget_spent_at): (i64, Option<String>) = transaction.query_row(
                "SELECT b.spent,r.budget_spent_at FROM review_budgets b JOIN review_requests r
                   ON r.attempt_id=b.attempt_id AND r.review_kind=b.review_kind
                 WHERE r.id=?1",
                params![request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let allowance = initial + extension;
            transaction.execute(
                "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                params![now, attempt],
            )?;
            transaction.execute("UPDATE tasks SET version=version+CASE WHEN attention='needs_recovery' THEN 0 ELSE 1 END,attention='needs_recovery',updated_at=?1 WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",params![now,attempt])?;
            transaction.execute(
                "UPDATE claims SET state='unknown',updated_at=?1 WHERE attempt_id=?2",
                params![now, attempt],
            )?;
            let existing: Option<(String, String)> = session_id.map(|session| {
                transaction.query_row(
                    "SELECT id,detail_json FROM recovery_records WHERE session_id=?1 AND state='attention_required' ORDER BY created_at LIMIT 1",
                    params![session],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()
            }).transpose()?.flatten();
            let mut review_detail = serde_json::json!({
                "kind":"provider_delivery_unknown",
                "review_request_id":request_id,
                "candidate_hash":candidate,
                "review_kind":kind,
                "review_delivery":"ambiguous",
                "spent_round_retained":true,
                "budget_spent_at":budget_spent_at,
                "budget_spent_at_before":spent_at,
                "budget_spent_at_after":budget_spent_at,
                "budget_before":{
                    "initial_allowance":initial,
                    "extension_allowance":extension,
                    "allowance_total":allowance,
                    "spent":spent_before,
                    "remaining":allowance-spent_before
                },
                "budget_after":{
                    "initial_allowance":initial,
                    "extension_allowance":extension,
                    "allowance_total":allowance,
                    "spent":spent_after,
                    "remaining":allowance-spent_after
                },
                "replacement_allowed_after_quiescence":!recheck,
                "review_delivery_reason":reason,
            });
            if recheck {
                review_detail["accounting_lane"] = serde_json::json!("final_repair_recheck");
            }
            if let Some((record, detail)) = existing {
                let mut merged: serde_json::Value =
                    serde_json::from_str(&detail).unwrap_or_default();
                if let (Some(target), Some(source)) =
                    (merged.as_object_mut(), review_detail.as_object())
                {
                    target.extend(source.clone());
                } else {
                    merged = review_detail;
                }
                transaction.execute(
                    "UPDATE recovery_records SET detail_json=?1,updated_at=?2 WHERE id=?3",
                    params![merged.to_string(), now, record],
                )?;
            } else {
                let mut incident_detail = review_detail;
                if let Some(target) = incident_detail.as_object_mut() {
                    target.insert("reason".to_owned(), serde_json::json!(reason));
                }
                transaction.execute(
                    "INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at) VALUES(?1,?2,?3,'attention_required',?4,?5,?5)",
                    params![uuid::Uuid::new_v4().to_string(),session_id,attempt,incident_detail.to_string(),now],
                )?;
            }
        }
        transaction.commit()?;
        Ok(())
    }
}

/// Native rechecks start a new turn of the exact stopped reviewer. Re-read
/// this binding under the resume transaction after provider preparation.
#[derive(PartialEq)]
pub(crate) struct RetainedReview {
    pub attempt: String,
    pub request: String,
    pub session: String,
    pub native: String,
    pub epoch: String,
    pub prompt: String,
}

pub(crate) fn retained_review(
    db: &Connection,
    bundles: &crate::provider_compatibility::BundleSet,
    request: &str,
) -> Result<Option<RetainedReview>> {
    if !final_repair_recheck_request(db, request)? {
        return Ok(None);
    }
    let (turn, prompt, hash, handoff, prompt_hash, handoff_hash):
        (RetainedReview, String, String, String, String, String) = db.query_row(
        "SELECT a.id,s.id,s.native_session_id,s.transcript_epoch,r.prompt_text,r.candidate_hash,r.handoff_json,
                r.prompt_hash,r.handoff_hash
         FROM final_repair_rechecks f JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
         JOIN attempts a ON a.id=f.attempt_id AND a.phase='code_review' AND a.status='running'
         JOIN tasks t ON t.id=a.task_id AND t.attention='none' AND t.archived_at IS NULL
         JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=a.id
           AND r.review_kind='code' AND r.candidate_hash=a.candidate_hash AND r.candidate_hash=f.candidate_hash
         JOIN snapshots snap ON snap.id=f.candidate_snapshot_id AND snap.attempt_id=a.id
           AND snap.kind='candidate' AND snap.complete=1 AND snap.manifest_hash=r.candidate_hash
         JOIN role_generations g ON g.id=f.reviewer_generation_id AND g.attempt_id=a.id
           AND g.status='exited' AND g.role='code_reviewer' AND g.config_revision=f.reviewer_settings_revision
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.effective_generation_id=g.id
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.role_generation_id=g.id
           AND s.native_session_id=pin.native_session_id AND s.native_session_id!=''
           AND s.transcript_epoch=pin.prior_epoch AND s.status='exited' AND s.validation_cell IS NULL
           AND EXISTS(SELECT 1 FROM review_requests previous
             WHERE previous.id=json_extract(s.invocation_input_json,'$.review_request_id')
               AND previous.session_id=s.id AND previous.role_generation_id=g.id
               AND previous.attempt_id=a.id AND previous.review_kind='code'
               AND (previous.id=r.id OR previous.delivery_state IN ('finished','abandoned')))
           AND json_extract(s.exit_json,'$.process_group_quiescent')=1
         WHERE f.review_request_id=?1 AND f.state='reserved' AND r.budget_spent_at IS NULL
           AND r.replacement_of IS NULL AND r.delivery_state IN ('reserved','nondelivered')
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)",
        [request], |row| {
            let prompt: String = row.get(4)?;
            let hash: String = row.get(5)?;
            let handoff: String = row.get(6)?;
            Ok((RetainedReview {
                attempt: row.get(0)?,
                request: request.to_owned(), session: row.get(1)?, native: row.get(2)?, epoch: row.get(3)?,
                prompt: review_prompt(&prompt, request, &hash, &handoff),
            }, prompt, hash, handoff, row.get(7)?, row.get(8)?))
        },
    ).optional()?.ok_or_else(|| anyhow!("The original reviewer's stopped native conversation is unavailable. Review the task."))?;
    let handoff: serde_json::Value = serde_json::from_str(&handoff)?;
    if hash.is_empty()
        || turn.prompt.len() > 512 * 1024
        || prompt_hash != crate::store::json_hash(&prompt)?
        || handoff_hash != crate::store::json_hash(&handoff)?
    {
        bail!("The retained review request no longer matches its saved input.")
    }
    match final_repair_code_review_binding(db, Some(bundles), &turn.attempt, None)? {
        RecheckBinding::Retained => Ok(Some(turn)),
        RecheckBinding::Held(reason) => bail!("{reason}"),
        RecheckBinding::Ordinary => bail!("The retained recheck changed. Refresh the task."),
    }
}

impl RetainedReview {
    pub(crate) fn bind(
        &self,
        db: &Connection,
        bundles: &crate::provider_compatibility::BundleSet,
        now: &str,
    ) -> Result<()> {
        crate::delivery::round::require(db, &self.attempt)?;
        if retained_review(db, bundles, &self.request)?.as_ref() != Some(self) {
            bail!("The retained review changed during resume preparation.")
        }
        target_admission::review(db, &self.attempt, &self.request)?;
        if db.execute(
            "UPDATE review_requests SET session_id=?1,role_generation_id=f.reviewer_generation_id,
                settings_revision=f.reviewer_settings_revision,delivery_state='launching',
                ambiguity_state='none',updated_at=?2
             FROM final_repair_rechecks f WHERE review_requests.id=?3 AND f.review_request_id=?3
               AND (review_requests.delivery_state='reserved' OR review_requests.ambiguity_state='proven_nondelivery')
               AND review_requests.delivery_state IN ('reserved','nondelivered')",
            params![self.session, now, self.request],
        )? != 1 {
            bail!("The dedicated review was already dispatched.")
        }
        db.execute(
            "UPDATE sessions SET invocation_input_json=json_set(invocation_input_json,
                '$.prompt',?1,'$.prompt_hash',?2,'$.review_request_id',?3) WHERE id=?4",
            params![
                self.prompt,
                crate::store::json_hash(&self.prompt)?,
                self.request,
                self.session
            ],
        )?;
        Ok(())
    }
}

pub(crate) fn reserve_review_resume(
    db: &Connection,
    session: &str,
    epoch: &str,
    dedicated: bool,
) -> Result<()> {
    let (request, attempt, kind): (String, String, String) = db.query_row(
        "SELECT r.id,a.id,r.review_kind FROM review_requests r
         JOIN attempts a ON a.id=r.attempt_id JOIN sessions s ON s.id=r.session_id
         JOIN role_generations g ON g.id=s.role_generation_id AND g.id=r.role_generation_id
           AND g.attempt_id=a.id AND g.config_revision=r.settings_revision
         WHERE s.id=?1 AND s.transcript_epoch=?2 AND r.delivery_state=?3
           AND r.review_kind=CASE g.role WHEN 'plan_reviewer' THEN 'plan' WHEN 'code_reviewer' THEN 'code' END
           AND r.candidate_hash=CASE r.review_kind WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END
           AND r.id=json_extract(s.invocation_input_json,'$.review_request_id')
           AND (?3='launching' OR r.budget_spent_at IS NOT NULL)
           AND a.id=(SELECT id FROM attempts WHERE task_id=a.task_id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id AND rr.consumed_at IS NULL)",
        params![session,epoch,if dedicated { "launching" } else { "delivered" }],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional()?.ok_or_else(||anyhow!("Only the exact outstanding review may resume."))?;
    if dedicated != final_repair_recheck_request(db, &request)? {
        bail!("A delivered dedicated recheck cannot spend another review.")
    }
    if !dedicated {
        gate::ordinary(db, &attempt, Step::FreshWork)?;
    }
    if kind != "plan" {
        crate::delivery::round::require(db, &attempt)?;
    }
    if !crate::workflow::progression::has_capacity(db, &attempt, if dedicated { 0 } else { 1 })? {
        bail!("The task review limit is exhausted. Increase it before resuming.")
    }
    if !dedicated && !review_available(db, &attempt, &kind)? {
        bail!("The review budget is exhausted. Add capacity before resuming.")
    }
    if db.execute(
        "INSERT INTO trip_review_resumes(invocation_id,request_id,dedicated)
         SELECT id,?1,?2 FROM resume_invocations WHERE session_id=?3 AND transcript_epoch=?4 AND state='reserved'",
        params![request,dedicated,session,epoch],
    )? != 1 {
        bail!("Missing native review reservation.")
    }
    Ok(())
}

pub(crate) fn reservation_current(
    db: &Connection,
    attempt: &str,
    request: &str,
    kind: &str,
) -> Result<bool> {
    let scope = replacement::scope_hash(db, attempt, kind)?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
         WHERE r.attempt_id=?1 AND r.id=?2 AND r.review_kind=?3 AND r.review_scope_hash IS ?4
           AND a.phase=?3||'_review' AND a.status='running' AND r.replacement_of IS NULL
           AND NOT EXISTS(SELECT 1 FROM attempts newer WHERE newer.task_id=a.task_id AND newer.rowid>a.rowid))",
        params![attempt, request, kind, scope], |r| r.get(0),
    )?)
}

pub(crate) fn review_available(db: &Connection, attempt: &str, kind: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_review_balances WHERE attempt_id=?1 AND review_kind=?2
           AND initial_left+extension_left+followup>0)",
        params![attempt, kind],
        |r| r.get(0),
    )?)
}

fn insert_review_request(
    connection: &Connection,
    attempt_id: &str,
    kind: &str,
    candidate: &str,
    prompt: &str,
    handoff: &serde_json::Value,
    now: &str,
) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let operation_key = crate::store::json_hash(
        &serde_json::json!({"attempt_id":attempt_id,"kind":kind,"candidate":candidate,"prompt":prompt,"handoff":handoff}),
    )?;
    if kind != "plan" {
        crate::delivery::round::require(connection, attempt_id)?;
    }
    let scope = replacement::scope_hash(connection, attempt_id, kind)?;
    connection.execute(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,prompt_hash,handoff_hash,
          delivery_state,created_at,updated_at,operation_key,prompt_text,handoff_json,review_scope_hash)
         VALUES(?1,?2,?3,?4,?5,?6,'reserved',?7,?7,?8,?9,?10,?11)",
        params![id,attempt_id,kind,candidate,crate::store::json_hash(&prompt)?,
            crate::store::json_hash(handoff)?,now,operation_key,prompt,handoff.to_string(),scope],
    )?;
    Ok(id)
}

enum RecheckLane {
    Ordinary,
    Dispatch(String, String),
    Closed,
}

/// A receipt replaces the ordinary allowance for the attempt's code reviews:
/// it binds one candidate and request, and once spent or settled it never
/// admits another code review.
fn final_repair_recheck_lane(
    connection: &Connection,
    attempt_id: &str,
    candidate: &str,
    prompt: &str,
    handoff: &serde_json::Value,
    now: &str,
) -> Result<RecheckLane> {
    let receipt: Option<(String, Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT state,candidate_hash,review_request_id
             FROM final_repair_rechecks WHERE attempt_id=?1",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    // `final_repair_code_review_binding` already held a final-repair attempt
    // without a valid receipt, so no receipt here means an ordinary attempt.
    let Some((state, bound, request)) = receipt else {
        return Ok(RecheckLane::Ordinary);
    };
    match state.as_str() {
        "authorized" => {
            let snapshot: String = connection
                .query_row(
                    "SELECT id FROM snapshots WHERE attempt_id=?1 AND kind='candidate'
                       AND manifest_hash=?2 AND complete=1",
                    params![attempt_id, candidate],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| anyhow!("the repaired candidate has no complete frozen snapshot"))?;
            let id = insert_review_request(
                connection, attempt_id, "code", candidate, prompt, handoff, now,
            )?;
            if connection.execute(
                "UPDATE final_repair_rechecks SET state='reserved',candidate_hash=?1,
                   candidate_snapshot_id=?2,review_request_id=?3,updated_at=?4
                 WHERE attempt_id=?5 AND state='authorized'",
                params![candidate, snapshot, id, now, attempt_id],
            )? != 1
            {
                bail!("the final-repair recheck receipt changed during reservation")
            }
            Ok(RecheckLane::Dispatch(id, "reserved".into()))
        }
        "reserved" => {
            if bound.as_deref() != Some(candidate) {
                bail!("the final-repair recheck is bound to a different candidate")
            }
            let request = request
                .ok_or_else(|| anyhow!("the reserved final-repair recheck lost its request"))?;
            let (delivery, prompt_hash, handoff_hash): (String, String, String) = connection
                .query_row(
                    "SELECT delivery_state,prompt_hash,handoff_hash FROM review_requests
                     WHERE id=?1",
                    params![request],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            if delivery != "nondelivered" {
                bail!("the final-repair recheck request is {delivery}")
            }
            if prompt_hash != crate::store::json_hash(&prompt)?
                || handoff_hash != crate::store::json_hash(handoff)?
            {
                bail!("the final-repair recheck must retry with identical prompt and handoff")
            }
            Ok(RecheckLane::Dispatch(request, delivery))
        }
        "spent" => {
            // Delivered and ambiguous requests resume before this point, so the
            // spent request left delivery without any verdict.
            close_final_repair_recheck(connection, attempt_id, "delivery_failed", now)?;
            Ok(RecheckLane::Closed)
        }
        _ => bail!("the final-repair recheck is settled; the attempt has no further code review"),
    }
}

/// Closes a spent receipt without a verdict and ends the attempt incomplete.
/// The request and its spend stay recorded.
fn close_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    if connection.execute(
        "UPDATE final_repair_rechecks SET state='closed',closed_reason=?1,updated_at=?2
         WHERE attempt_id=?3 AND state='spent'",
        params![reason, now, attempt_id],
    )? != 1
    {
        bail!("the final-repair recheck receipt is not spent")
    }
    connection.execute(
        "UPDATE attempts SET phase='needs_input',updated_at=?1 WHERE id=?2",
        params![now, attempt_id],
    )?;
    connection.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE WHEN attention IN ('paused','pause_requested','needs_recovery')
           THEN attention ELSE 'needs_input' END,updated_at=?1
         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
        params![now, attempt_id],
    )?;
    crate::trip::retire_unmatchable_transition_proposals(
        connection,
        attempt_id,
        "final_repair_recheck_closed",
        now,
    )?;
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.closed','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"closed_reason":reason}).to_string(),
            now
        ],
    )?;
    Ok(())
}

/// The delivered final-repair recheck whose reviewer session exited without
/// an eligible structured result. The exited session can never report, so the
/// delivery consumed the one shot.
pub(crate) fn unanswered_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT r.id FROM final_repair_rechecks f
             JOIN review_requests r ON r.id=f.review_request_id
             JOIN sessions s ON s.id=r.session_id
             WHERE f.attempt_id=?1 AND f.state='spent' AND r.delivery_state='delivered'
               AND s.status='exited'
               AND NOT EXISTS(SELECT 1 FROM role_results rr
                 WHERE rr.role_generation_id=r.role_generation_id AND rr.session_id=r.session_id
                   AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
                   AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
                   AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash)",
            params![attempt_id],
            |row| row.get(0),
        )
        .optional()?)
}

/// Retires the unanswered recheck request and closes its receipt; returns the
/// request, or `None` when there is nothing left to close.
pub(crate) fn close_unanswered_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    now: &str,
) -> Result<Option<String>> {
    let Some(request) = unanswered_final_repair_recheck(connection, attempt_id)? else {
        return Ok(None);
    };
    connection.execute(
        "UPDATE review_requests SET delivery_state='abandoned',feedback=?1,updated_at=?2
         WHERE id=?3 AND delivery_state='delivered'",
        params![
            "the final-repair recheck reviewer exited without an eligible structured result",
            now,
            request
        ],
    )?;
    close_final_repair_recheck(
        connection,
        attempt_id,
        "reviewer_exited_without_result",
        now,
    )?;
    Ok(Some(request))
}

fn final_repair_recheck_request(connection: &Connection, request_id: &str) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=?1)",
        params![request_id],
        |row| row.get(0),
    )?)
}

fn spend_final_repair_recheck(connection: &Connection, request_id: &str, now: &str) -> Result<()> {
    if connection.execute(
        "UPDATE final_repair_rechecks SET state='spent',spent_at=?1,updated_at=?1
         WHERE review_request_id=?2 AND state='reserved'",
        params![now, request_id],
    )? != 1 && !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE review_request_id=?1 AND state='spent')",
        [request_id],|r|r.get::<_,bool>(0))? {
        bail!("The recheck delivery is no longer current.")
    }
    Ok(())
}

/// Records the verdict when `request_id` is the final-repair recheck and
/// returns whether it was. Only an explicit approval continues; any other
/// verdict closes the lane and the caller ends the attempt incomplete.
pub(crate) fn settle_final_repair_recheck(
    connection: &Connection,
    request_id: &str,
    verdict: &str,
    now: &str,
) -> Result<bool> {
    if !final_repair_recheck_request(connection, request_id)? {
        return Ok(false);
    }
    if connection.execute(
        "UPDATE final_repair_rechecks SET
           state=CASE WHEN ?1='approved' THEN 'approved' ELSE 'closed' END,verdict=?1,
           closed_reason=CASE WHEN ?1='approved' THEN NULL ELSE 'nonapproval' END,updated_at=?2
         WHERE review_request_id=?3 AND state='spent'",
        params![verdict, now, request_id],
    )? != 1
    {
        bail!("the final-repair recheck verdict does not match its spent receipt")
    }
    if verdict == "approved" {
        // Older approvals did not distinguish a pending follow-up from an already issued one.
        connection.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             SELECT 'final-recheck:'||f.review_request_id,f.operation_id,'service',
                'attempt.final_recheck.approved','attempt',f.attempt_id,
                json_object('cycle',a.final_repair_round,'request_id',f.review_request_id,
                    'candidate_hash',f.candidate_hash),?2
             FROM final_repair_rechecks f JOIN attempts a ON a.id=f.attempt_id
             WHERE f.review_request_id=?1",
            params![request_id, now],
        )?;
        connection.execute(
            "UPDATE trip_recheck_lineage SET native_session_id=s.native_session_id
             FROM review_requests r JOIN sessions s ON s.id=r.session_id
             WHERE r.id=?1 AND r.replacement_operation=trip_recheck_lineage.operation_id
               AND s.transcript_epoch=trip_recheck_lineage.prior_epoch
               AND trip_recheck_lineage.native_session_id IS NULL",
            [request_id],
        )?;
    }
    Ok(true)
}

/// Opens a dedicated final repair when a final review asks for
/// changes. Both result consumers call this in the transaction that then
/// consumes `final_result_id` and applies the verdict, so the receipt, the
/// repair round and the verdict commit together or not at all. Every binding
/// is derived from the ledger: the delivered final request and its unconsumed
/// authenticated result, the latest finished code approval of the same
/// candidate, and that approval's reviewer, who is retained for the recheck.
/// Invalid evidence aborts the transaction. A valid rejection with no available
/// repair returns false so the caller can record the verdict and wait.
pub(crate) fn try_begin_normal_final_repair(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    final_request_id: &str,
    final_result_id: &str,
    now: &str,
) -> Result<bool> {
    type AttemptState = (
        String,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let (task_id, round, task_version, plan_hash, configuration_hash, candidate): AttemptState =
        connection.query_row(
            "SELECT a.task_id,a.final_repair_round,t.version,a.plan_hash,a.configuration_hash,
                    a.candidate_hash
             FROM attempts a JOIN tasks t ON t.id=a.task_id WHERE a.id=?1",
            params![attempt_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?;
    let (Some(plan_hash), Some(candidate)) = (plan_hash, candidate) else {
        bail!("final request_changes requires the approved plan and the frozen candidate")
    };
    let final_bound: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests r
           JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
             AND g.role='final_verifier'
           JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id
           JOIN role_results rr ON rr.id=?3 AND rr.role_generation_id=g.id AND rr.session_id=s.id
           WHERE r.id=?2 AND r.attempt_id=?1 AND r.review_kind='final'
             AND r.candidate_hash=?4 AND rr.outcome IN ('request_changes','needs_rework')
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id)
             AND ((r.delivery_state='delivered' AND rr.consumed_at IS NULL AND rr.outcome='request_changes')
               OR (r.delivery_state='finished' AND r.verdict=rr.outcome AND rr.consumed_at IS NOT NULL))
             AND r.id=?5
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')='final'
             AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash)",
        params![attempt_id, final_request_id, final_result_id, candidate,
            gate::latest_relevant(connection, attempt_id, None)?],
        |row| row.get(0),
    )?;
    if !final_bound {
        bail!("final request_changes is not the delivered final request's unconsumed authenticated result for the frozen candidate")
    }
    let approval: Option<(String, String, String, i64)> = connection
        .query_row(
            "SELECT id,role_generation_id,session_id,settings_revision FROM review_requests
         WHERE attempt_id=?1 AND review_kind='code' AND delivery_state='finished'
           AND verdict='approved' AND candidate_hash=?2
           AND rowid=(SELECT MAX(rowid) FROM review_requests WHERE attempt_id=?1
             AND review_kind='code' AND delivery_state='finished')",
            params![attempt_id, candidate],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((approved, generation, session, revision)) = approval else {
        // A later final request has superseded the waiver as the latest review.
        // Its saved publication can still explain the absence of a code approval.
        let waived: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_progression_decisions d
             WHERE d.attempt_id=?1 AND d.action='waive' AND d.gate='code_review'
               AND json_extract(d.detail_json,'$.candidate.manifest_hash')=?2
               AND json_extract(d.detail_json,'$.candidate.freeze_id') IS
                 (SELECT id FROM freeze_intents WHERE attempt_id=?1 AND kind='candidate'
                   AND state='complete' ORDER BY rowid DESC LIMIT 1))",
            params![attempt_id, candidate],
            |row| row.get(0),
        )?;
        if waived {
            return Ok(false);
        }
        bail!("The latest code review does not approve this candidate.")
    };
    let reviewer_bound: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
           WHERE g.id=?2 AND s.id=?3 AND g.attempt_id=?1 AND g.role='code_reviewer')",
        params![attempt_id, generation, session],
        |row| row.get(0),
    )?;
    if !reviewer_bound {
        bail!("the approving code reviewer's generation and session do not belong to this attempt")
    }
    if round > 0 {
        let approved_recheck: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f
             JOIN review_requests r ON r.id=f.review_request_id AND r.attempt_id=f.attempt_id
             WHERE f.attempt_id=?1 AND f.state='approved' AND f.review_request_id=?2
               AND f.candidate_hash=?3 AND f.reviewer_generation_id=?4 AND f.reviewer_session_id=?5
               AND (r.replacement_of IS NULL OR (r.replacement_operation=f.operation_id
                 AND json_extract(f.detail_json,'$.replacement_of')=r.replacement_of
                 AND json_extract(f.detail_json,'$.replacement_generation_id')=?4
                 AND json_extract(f.detail_json,'$.replacement_session_id')=?5
                 AND EXISTS(SELECT 1 FROM trip_repair_history h WHERE h.attempt_id=f.attempt_id
                   AND h.review_request_id=r.replacement_of AND h.state='closed' AND h.verdict IS NULL))))",
            params![attempt_id, approved, candidate, generation, session],
            |r| r.get(0),
        )?;
        if !approved_recheck {
            bail!("The latest approval is not the prior repair's exact recheck.")
        }
    }
    if let Err(error) = gate::ordinary(connection, attempt_id, Step::FreshWork) {
        if !gate::held(&error) {
            return Err(error);
        }
        return Ok(false);
    }
    if !crate::workflow::progression::repair_available(connection, attempt_id)? {
        return Ok(false);
    }
    let profile_hash: Option<String> = connection
        .query_row(
            "SELECT p.profile_hash FROM trip_attempt_profiles p JOIN sessions s ON s.id=?3
         WHERE p.attempt_id=?1 AND p.role='code_reviewer' AND p.settings_revision=?2
           AND CASE WHEN json_valid(s.invocation_input_json)
             THEN json_extract(s.invocation_input_json,'$.review_request_id')=?4 ELSE 0 END
           AND (?5=0 OR EXISTS(SELECT 1 FROM final_repair_rechecks f
             JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
             WHERE f.attempt_id=?1 AND pin.native_session_id=s.native_session_id))",
            params![attempt_id, revision, session, approved, round],
            |row| row.get(0),
        )
        .optional()?;
    let Some(profile_hash) = profile_hash else {
        return Ok(false);
    };
    if !matches!(
        retained_reviewer_binding(
            connection,
            bundles,
            attempt_id,
            &task_id,
            &generation,
            &session,
            revision,
            &profile_hash,
        )?,
        RecheckBinding::Retained
    ) {
        return Ok(false);
    }
    let budget: Option<(i64, i64)> = connection
        .query_row(
            "SELECT initial_allowance+extension_allowance,spent FROM review_budgets
             WHERE attempt_id=?1 AND review_kind='code'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let epoch: String = connection.query_row(
        "SELECT transcript_epoch FROM sessions WHERE id=?1",
        [&session],
        |r| r.get(0),
    )?;
    if round > 0 {
        archive_repair(connection, attempt_id, round)?;
    }
    let cycle = round
        .checked_add(1)
        .ok_or_else(|| anyhow!("Repair history is out of range"))?;
    let detail = serde_json::json!({
        "cycle":cycle,"reviewer_epoch":epoch,
        "provenance_kind":"normal_final_request_changes",
        "attempt_id":attempt_id,"task_version":task_version,"plan_hash":plan_hash,
        "configuration_hash":configuration_hash,
        "prior_code_approval":{"review_request_id":approved,"candidate_hash":candidate},
        "final_request_changes":{"review_request_id":final_request_id,
            "role_result_id":final_result_id,"candidate_hash":candidate},
        "retained_code_reviewer":{"role_generation_id":generation,"session_id":session,
            "settings_revision":revision,"profile_hash":profile_hash},
        "ordinary_code_budget":budget.map(|(allowance, spent)| serde_json::json!({"allowance":allowance,"spent":spent})),
        "final_repair_recheck":{"allowance":1,"spent":0},
    });
    connection.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,
           request_hash,authorized_task_version,plan_hash,configuration_hash,
           approved_code_request_id,prior_candidate_hash,final_request_id,final_result_id,
           reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
           reviewer_profile_hash,detail_json,state,created_at,updated_at)
         VALUES(?1,?2,'normal_final_request_changes',?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,
           ?15,?16,'authorized',?17,?17)",
        params![
            attempt_id,
            task_id,
            format!("final-repair:{final_result_id}"),
            crate::store::json_hash(&detail)?,
            task_version,
            plan_hash,
            configuration_hash,
            approved,
            candidate,
            final_request_id,
            final_result_id,
            generation,
            session,
            revision,
            profile_hash,
            detail.to_string(),
            now
        ],
    )?;
    if connection.execute(
        "UPDATE attempts SET final_repair_round=final_repair_round+1 WHERE id=?1 AND final_repair_round=?2",
        params![attempt_id,round],
    )? != 1
    {
        bail!("the attempt's final repair round changed before the receipt was created")
    }
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.authorized','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            format!("final-repair:{final_result_id}"),
            attempt_id,
            detail.to_string(),
            now
        ],
    )?;
    Ok(true)
}

pub(crate) fn archive_repair(db: &Connection, attempt: &str, round: i64) -> Result<()> {
    // Reopening a rejected dedicated review consumes another repair. Merely
    // recording its verdict does not pass through this boundary.
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=?1
         AND state='closed' AND verdict IS NOT NULL)",
        [attempt],
        |r| r.get::<_, bool>(0),
    )? {
        gate::ordinary(db, attempt, Step::FreshWork)?;
    }
    if db.execute(
        "INSERT INTO trip_repair_history SELECT ?1,f.* FROM final_repair_rechecks f
         WHERE attempt_id=?2 AND state IN ('approved','closed') AND spent_at IS NOT NULL",
        params![round, attempt],
    )? != 1
    {
        bail!("Resolve the previous repair delivery before starting another cycle.")
    }
    db.execute(
        "DELETE FROM final_repair_rechecks WHERE attempt_id=?1",
        [attempt],
    )?;
    Ok(())
}

/// How a code review of this attempt must be reserved.
pub(crate) enum RecheckBinding {
    /// Outside the final repair round: the ordinary allowance applies.
    Ordinary,
    /// The receipt governs the review, under its retained reviewer only.
    Retained,
    /// Nothing may be reserved or spent until a person resolves this.
    Held(String),
}

/// Decides whether a code review may be reserved, launched or have its
/// result consumed, before any reviewer binding could be refreshed. `active`
/// is an existing request and whether it already left `reserved`. A
/// final-repair attempt without a valid receipt never falls back to the
/// ordinary allowance, and in that round any existing request must be the
/// receipt's own recheck of the repaired candidate. A receipt that is still
/// open keeps its retained reviewer: a newer activated profile, changed
/// binding or stale capability evidence holds the attempt rather than
/// substituting. A request already launched keeps its retained reviewer as it
/// was checked at reservation.
pub(crate) fn final_repair_code_review_binding(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    active: Option<(&str, bool)>,
) -> Result<RecheckBinding> {
    let (task_id, round, plan_hash, configuration_hash): (
        String,
        i64,
        Option<String>,
        Option<String>,
    ) = connection.query_row(
        "SELECT task_id,final_repair_round,plan_hash,configuration_hash FROM attempts WHERE id=?1",
        params![attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )?;
    type Receipt = (
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
    );
    let receipt: Option<Receipt> = connection
        .query_row(
            "SELECT task_id,plan_hash,configuration_hash,state,reviewer_generation_id,
                    reviewer_session_id,reviewer_settings_revision,reviewer_profile_hash,
                    review_request_id,candidate_hash
             FROM final_repair_rechecks WHERE attempt_id=?1",
            params![attempt_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                ))
            },
        )
        .optional()?;
    let held = |reason: &str| Ok(RecheckBinding::Held(reason.to_owned()));
    let receipt = match (round, receipt) {
        (0, None) => return Ok(RecheckBinding::Ordinary),
        (1.., Some(receipt)) => receipt,
        (0, Some(_)) => {
            return held("a final-repair recheck receipt exists outside the final repair round")
        }
        (1.., None) => return held("the final repair round has no dedicated recheck receipt, and an ordinary code review cannot replace it"),
        (_, _) => return held("invalid final repair round"),
    };
    let (
        receipt_task,
        receipt_plan,
        receipt_configuration,
        state,
        generation,
        session,
        revision,
        profile,
        receipt_request,
        receipt_candidate,
    ) = receipt;
    if receipt_task != task_id
        || plan_hash.as_deref() != Some(receipt_plan.as_str())
        || receipt_configuration != configuration_hash
    {
        return held("the recheck receipt no longer binds this attempt's task, approved plan and configuration");
    }
    if let Some((request_id, launched)) = active {
        let dedicated: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
               WHERE r.id=?1 AND r.attempt_id=?2 AND r.review_kind='code'
                 AND r.candidate_hash=a.candidate_hash AND r.candidate_hash IS ?3)",
            params![request_id, attempt_id, receipt_candidate],
            |row| row.get(0),
        )?;
        if !dedicated
            || receipt_request.as_deref() != Some(request_id)
            || !matches!(state.as_str(), "reserved" | "spent")
        {
            return held("the attempt's active code review is not its receipt's dedicated recheck of the repaired candidate");
        }
        if launched {
            if !connection.query_row(
                "SELECT count(*)=2 FROM sqlite_schema WHERE type='table'
                 AND name IN ('trip_recheck_lineage','trip_review_resumes')",
                [],
                |row| row.get::<_, bool>(0),
            )? {
                return held("The retained conversation has no native invocation proof.");
            }
            if replacement::linked_recheck(connection, request_id)? {
                return Ok(RecheckBinding::Retained);
            }
            let exact: bool = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM review_requests r
                 JOIN final_repair_rechecks f ON f.review_request_id=r.id
                 JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
                 JOIN sessions s ON s.id=f.reviewer_session_id AND s.native_session_id=pin.native_session_id
                   AND s.role_generation_id=f.reviewer_generation_id
                   AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
                 JOIN trip_review_resumes m ON m.request_id=r.id AND m.dedicated=1
                 JOIN resume_invocations i ON i.id=m.invocation_id AND i.session_id=s.id
                   AND i.transcript_epoch=s.transcript_epoch AND i.prior_transcript_epoch=pin.prior_epoch
                   AND i.resume_ordinal=s.resume_count
                   AND ((r.delivery_state='launching' AND i.state IN ('reserved','spawning'))
                     OR (r.delivery_state IN ('delivered','ambiguous') AND f.state='spent'
                       AND i.state IN ('running','exited','delivery_unknown')))
                 WHERE r.id=?1 AND r.replacement_of IS NULL AND r.session_id=s.id
                   AND r.role_generation_id=f.reviewer_generation_id
                   AND r.settings_revision=f.reviewer_settings_revision)",
                [request_id], |row| row.get(0),
            )?;
            if !exact {
                return held("The dedicated review lost its retained conversation binding.");
            }
            return Ok(RecheckBinding::Retained);
        }
    }
    if !matches!(state.as_str(), "authorized" | "reserved") {
        return Ok(RecheckBinding::Retained);
    }
    if !connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='trip_recheck_lineage')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return held("The original reviewer conversation has no saved identity.");
    }
    let pinned: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM final_repair_rechecks f
         JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.native_session_id=pin.native_session_id
           AND s.transcript_epoch=pin.prior_epoch
         WHERE f.attempt_id=?1 AND COALESCE(json_extract(f.detail_json,'$.reviewer_epoch'),pin.prior_epoch)=pin.prior_epoch)",
        [attempt_id], |row| row.get(0),
    )?;
    if !pinned {
        return held("The original code reviewer conversation is unavailable.");
    }
    retained_reviewer_binding(
        connection,
        bundles,
        attempt_id,
        &task_id,
        &generation,
        &session,
        revision,
        &profile,
    )
}

fn retained_reviewer_binding(
    connection: &Connection,
    bundles: Option<&crate::provider_compatibility::BundleSet>,
    attempt_id: &str,
    task_id: &str,
    generation: &str,
    session: &str,
    revision: i64,
    profile: &str,
) -> Result<RecheckBinding> {
    let held = |reason: &str| Ok(RecheckBinding::Held(reason.to_owned()));
    let input: Option<String> = connection.query_row(
        "SELECT s.invocation_input_json FROM role_generations g
         JOIN role_settings rs ON rs.task_id=?4 AND rs.role=g.role AND rs.effective_generation_id=g.id
         JOIN sessions s ON s.role_generation_id=g.id AND s.id=?3
         JOIN review_requests r ON r.id=CASE WHEN json_valid(s.invocation_input_json)
             THEN json_extract(s.invocation_input_json,'$.review_request_id') END
           AND r.role_generation_id=g.id AND r.session_id=s.id AND r.attempt_id=g.attempt_id
           AND r.review_kind='code' AND r.settings_revision=g.config_revision
         WHERE g.id=?2 AND g.attempt_id=?1 AND g.role='code_reviewer' AND g.config_revision=?5
           AND g.status='exited' AND s.status='exited' AND s.validation_cell IS NULL
           AND length(trim(s.native_session_id))>0 AND length(s.transcript_epoch)>0
           AND CASE WHEN json_valid(s.exit_json) THEN json_extract(s.exit_json,'$.process_group_quiescent')=1 ELSE 0 END
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE session_id=s.id AND state!='resolved_quiescent')
           AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=g.attempt_id
               AND newer.role=g.role AND newer.lane_id=g.lane_id AND newer.generation>g.generation)",
        params![attempt_id, generation, session, task_id, revision], |row| row.get(0),
    ).optional()?;
    let Some(input) = input else {
        return held(
            "The original code reviewer is unavailable. Review the task before continuing.",
        );
    };
    let input = serde_json::from_str(&input)?;
    if let Err(error) = Store::validate_resume_provenance_in(connection, session, &input) {
        return held(&format!(
            "The original reviewer input could not be verified. Review the task before continuing. {error}"
        ));
    }
    let bound: Option<(i64, String, String, Option<String>)> = connection
        .query_row(
            "SELECT settings_revision,profile_hash,project_config_revision_id,capability_id
             FROM trip_attempt_profiles WHERE attempt_id=?1 AND role='code_reviewer'",
            params![attempt_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((bound_revision, bound_profile, configuration, capability)) = bound else {
        return held("the attempt has no code reviewer profile binding");
    };
    if bound_revision != revision || bound_profile != profile {
        return held("the attempt's code reviewer profile is no longer the retained reviewer's");
    }
    let replacement_pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM trip_task_profile_activations
           WHERE task_id=?1 AND role='code_reviewer' AND project_config_revision_id=?2
             AND settings_revision>?3)",
        params![task_id, configuration, revision],
        |row| row.get(0),
    )?;
    if replacement_pending {
        return held("a newer activated code reviewer profile is waiting; the dedicated recheck keeps the retained reviewer, so a person must decide how to continue");
    }
    let current_capability: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM capabilities c
           JOIN trip_attempt_profiles p ON p.capability_id=c.id AND p.capability_key=c.config_hash
           JOIN sessions s ON s.id=?3 AND s.capability_key=p.capability_key
           WHERE p.attempt_id=?2 AND p.role='code_reviewer' AND c.role=p.role
             AND c.provider=s.provider AND c.executable_version=s.executable_version
             AND c.id=?1 AND c.mode='interactive_pty' AND c.status='supported')",
        params![capability, attempt_id, session],
        |row| row.get(0),
    )?;
    if (!current_capability && capability.is_some())
        || (capability.is_none()
            && crate::trip::first_use::session_binding(connection, session)?.is_none())
        || !crate::store::session_capability_is_current_in(connection, session, bundles)?
    {
        return held("the retained code reviewer's capability evidence is no longer current");
    }
    Ok(RecheckBinding::Retained)
}

#[derive(Debug, thiserror::Error)]
#[error("final-repair recheck held: {reason}")]
pub(crate) struct ReleasedRecheck {
    pub request_id: String,
    reason: String,
}

/// Release only an untouched reservation. Native binding writes the session,
/// invocation and launch state atomically, so any of them fences recovery.
pub(crate) fn hold_final_repair_recheck(
    connection: &Connection,
    attempt_id: &str,
    reason: &str,
    now: &str,
) -> Result<Option<String>> {
    let released: Option<String> = connection.query_row(
        "UPDATE review_requests SET delivery_state='nondelivered',
            ambiguity_state='proven_nondelivery',updated_at=?2
         WHERE attempt_id=?1 AND review_kind='code' AND delivery_state='reserved'
           AND ambiguity_state='none' AND budget_spent_at IS NULL AND verdict IS NULL
           AND session_id IS NULL AND role_generation_id IS NULL AND settings_revision IS NULL
           AND EXISTS(SELECT 1 FROM final_repair_rechecks f WHERE f.attempt_id=?1
             AND f.review_request_id=review_requests.id AND f.state='reserved' AND f.spent_at IS NULL
             AND f.candidate_hash=review_requests.candidate_hash)
           AND NOT EXISTS(SELECT 1 FROM trip_review_resumes m WHERE m.request_id=review_requests.id)
           AND NOT EXISTS(SELECT 1 FROM role_results rr JOIN final_repair_rechecks f
               ON f.reviewer_session_id=rr.session_id AND f.attempt_id=?1
               WHERE json_extract(rr.metadata_json,'$.review_request_id')=review_requests.id)
         RETURNING id",
        params![attempt_id, now], |row| row.get(0),
    ).optional()?;
    connection.execute(
        "UPDATE tasks SET version=version+1,
         attention=CASE WHEN attention IN ('paused','pause_requested','needs_recovery')
           THEN attention ELSE 'needs_input' END,updated_at=?1
         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
        params![now, attempt_id],
    )?;
    connection.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','attempt.final_repair_recheck.held','attempt',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            attempt_id,
            serde_json::json!({"reason":reason,"released_request_id":released}).to_string(),
            now
        ],
    )?;
    Ok(released)
}

#[cfg(test)]
#[test]
fn desktop_checkpoint_requires_the_reviewed_quiescent_source_and_stored_snapshot() -> Result<()> {
    use crate::server::web_operation_tests::{seed_binding, server_test_application};

    let (root, app, _, _) = server_test_application();
    let previous = seed_binding(&app, "implementer", 3, "previous");
    let writer = seed_binding(&app, "implementer", 4, "writer");
    let generation = writer.role_generation_id.as_str();
    app.store.lock()?.execute(
        "INSERT INTO role_settings(id,task_id,role,revision,config_json,effective_generation_id,created_at)
         VALUES('writer','task','implementer',1,'{}',?1,'now')",
        [generation],
    )?;
    let reserve = |source: &str| {
        app.reviews
            .reserve_freeze("attempt", "checkpoint", Some(source))
    };
    let busy = reserve(generation).unwrap_err();
    assert!(busy.to_string().contains("writer is active"));
    {
        let connection = app.store.lock()?;
        connection.execute_batch(
            "UPDATE role_generations SET status='exited' WHERE role='implementer';
             UPDATE sessions SET status='exited',exit_json=json_object('process_group_quiescent',0)
             WHERE role_generation_id IN (SELECT id FROM role_generations WHERE role='implementer');",
        )?;
    }
    let unresolved = reserve(generation).unwrap_err();
    assert!(unresolved.to_string().contains("quiescent source"));
    app.store.lock()?.execute(
        "UPDATE sessions SET exit_json=json_object('process_group_quiescent',1)
         WHERE id IN (?1,?2)",
        params![writer.session_id, previous.session_id],
    )?;
    let stale = app
        .reviews
        .freeze_checkpoint("attempt", &previous.role_generation_id)
        .unwrap_err();
    assert!(stale.to_string().contains("implementer changed"));
    assert_eq!(
        app.store
            .lock()?
            .query_row("SELECT count(*) FROM freeze_intents", [], |row| {
                row.get::<_, i64>(0)
            })?,
        0
    );

    let freeze_id = reserve(generation)?;
    {
        let connection = app.store.lock()?;
        connection.execute(
            "INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,
                                   complete,created_at,source_role_generation_id)
             VALUES('snapshot','attempt','checkpoint','base','hash','{}',1,'now',?1)",
            [&previous.role_generation_id],
        )?;
        connection.execute(
            "UPDATE freeze_intents SET state='complete',result_snapshot_id='snapshot' WHERE id=?1",
            [&freeze_id],
        )?;
        let result = || {
            ReviewService::checkpoint_result(
                &connection,
                &freeze_id,
                "snapshot",
                "hash",
                "attempt",
                generation,
            )
        };
        assert!(result().is_err());
        connection.execute(
            "UPDATE snapshots SET source_role_generation_id=?1 WHERE id='snapshot'",
            [generation],
        )?;
        assert_eq!(
            result()?,
            serde_json::json!({
                "snapshot_id":"snapshot","manifest_hash":"hash","kind":"checkpoint",
                "attempt_id":"attempt","source_role_generation_id":generation
            })
        );
    }
    std::fs::remove_dir(&app.paths.socket_dir)?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn dedicated_review_pins_native_conversation_and_invalidates_same_hash_conformance() -> Result<()> {
    use crate::server::web_operation_tests::{seed_binding, server_test_application};

    let (root, app, _, _) = server_test_application();
    let code = seed_binding(&app, "code_reviewer", 1, "code");
    let verifier = seed_binding(&app, "final_verifier", 1, "final");
    let db = app.store.lock()?;
    db.execute_batch(
        "UPDATE attempts SET phase='code_review',plan_hash='plan',candidate_hash='same',
            final_repair_round=0,manager_conformance_revision=7 WHERE id='attempt';
         INSERT INTO snapshots(id,attempt_id,kind,snapshot_base,manifest_hash,manifest_json,complete,created_at)
            VALUES('snapshot','attempt','candidate','base','same','{}',1,'now');",
    )?;
    db.execute(
        "UPDATE sessions SET native_session_id='original' WHERE id=?1",
        [&code.session_id],
    )?;
    for (id, binding, verdict) in [
        ("code", &code, "approved"),
        ("final", &verifier, "request_changes"),
    ] {
        db.execute(
            "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
                session_id,settings_revision,prompt_hash,handoff_hash,delivery_state,verdict,created_at,updated_at)
             VALUES(?1,'attempt',?1,'same',?2,?3,1,'p','h','finished',?4,'now','now')",
            params![id, binding.role_generation_id, binding.session_id, verdict],
        )?;
    }
    db.execute(
        "INSERT INTO role_results(id,operation_id,session_id,role_generation_id,outcome,summary,
            evidence_json,metadata_json,created_at,consumed_at)
         VALUES('result','report',?1,?2,'request_changes','repair','[]',
            json_object('review_request_id','final','review_kind','final','candidate_hash','same'),'now','now')",
        params![verifier.session_id, verifier.role_generation_id],
    )?;
    // The unavailable profile must not mask evidence from a foreign session.
    let open = || try_begin_normal_final_repair(&db, None, "attempt", "final", "result", "now");
    assert!(!open()?);
    db.execute(
        "UPDATE review_requests SET session_id=?1 WHERE id='code'",
        [&verifier.session_id],
    )?;
    assert!(open()
        .unwrap_err()
        .to_string()
        .contains("generation and session"));
    db.execute(
        "UPDATE review_requests SET session_id=?1 WHERE id='code'",
        [&code.session_id],
    )?;
    db.execute(
        "UPDATE attempts SET final_repair_round=1 WHERE id='attempt'",
        [],
    )?;
    db.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,request_hash,
            authorized_task_version,plan_hash,approved_code_request_id,prior_candidate_hash,final_request_id,
            final_result_id,reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,
            reviewer_profile_hash,detail_json,state,created_at,updated_at)
         VALUES('attempt','task','normal_final_request_changes','cycle','request',1,'plan','code','same',
            'final','result',?1,?2,1,'profile','{}','authorized','now','now')",
        params![code.role_generation_id, code.session_id],
    )?;
    let revision: i64 = db.query_row(
        "SELECT manager_conformance_revision FROM attempts WHERE id='attempt'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(revision, 8);
    assert!(matches!(
        final_repair_code_review_binding(&db, None, "attempt", None)?,
        RecheckBinding::Held(_)
    ));
    let RecheckLane::Dispatch(request, _) = final_repair_recheck_lane(
        &db,
        "attempt",
        "same",
        "review",
        &serde_json::json!({}),
        "now",
    )?
    else {
        bail!("Expected a dedicated recheck")
    };
    drop(db);
    assert!(app
        .reviews
        .bind_launch_intent(&request, &code.session_id, &code.role_generation_id, 1)
        .is_err());
    let db = app.store.lock()?;
    let pin: (String, String) = db.query_row(
        "SELECT native_session_id,prior_epoch FROM trip_recheck_lineage WHERE operation_id='cycle'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(pin, ("original".to_owned(), code.transcript_epoch));
    drop(db);
    let error = app
        .reviews
        .reserve_request("attempt", "code", "review", serde_json::json!({}))
        .unwrap_err();
    let held = error
        .downcast_ref::<ReleasedRecheck>()
        .expect("Expected released recheck");
    assert_eq!(held.request_id, request);
    let db = app.store.lock()?;
    let released: bool = db.query_row(
        "SELECT r.delivery_state='nondelivered' AND r.ambiguity_state='proven_nondelivery'
           AND r.budget_spent_at IS NULL AND f.state='reserved' AND f.spent_at IS NULL
           AND u.reserved=0 FROM review_requests r JOIN final_repair_rechecks f ON f.review_request_id=r.id
           JOIN trip_review_usage u ON u.task_id=f.task_id WHERE r.id=?1",
        [&request], |row| row.get(0),
    )?;
    assert!(released);
    drop(db);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[cfg(test)]
#[test]
fn native_review_resume_charges_one_delivery_and_releases_proven_nondelivery() -> Result<()> {
    use crate::server::web_operation_tests::{seed_binding, server_test_application};
    use crate::workflow::progression::{has_capacity, ordinary_correction_held};

    let (root, app, _, _) = server_test_application();
    let reviewer = seed_binding(&app, "code_reviewer", 1, "reviewer");
    let db = app.store.lock()?;
    db.execute_batch(
        "UPDATE attempts SET phase='code_review',candidate_hash='hash' WHERE id='attempt';
         INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,spent)
            VALUES('budget','attempt','code',5,4);
         INSERT INTO trip_review_limits(task_id,delivery_cap) VALUES('task',1);",
    )?;
    db.execute(
        "INSERT INTO review_requests(id,attempt_id,review_kind,candidate_hash,role_generation_id,
            session_id,settings_revision,prompt_hash,handoff_hash,delivery_state,budget_spent_at,created_at,updated_at)
         VALUES('review','attempt','code','hash',?1,?2,1,'p','h','delivered','now','now','now')",
        params![reviewer.role_generation_id, reviewer.session_id],
    )?;
    let reserve = |epoch: &str, ordinal: i64| -> Result<()> {
        db.execute(
            "UPDATE sessions SET transcript_epoch=?1,invocation_input_json=json_object('review_request_id','review')
             WHERE id=?2",
            params![epoch, reviewer.session_id],
        )?;
        db.execute(
            "INSERT INTO resume_invocations(id,session_id,resume_ordinal,transcript_epoch,
                launch_config_json,capability_key,capability_identity_json,state,created_at,updated_at)
             VALUES(?1,?2,?3,?1,'{}','key','{}','reserved','now','now')",
            params![epoch, reviewer.session_id, ordinal],
        )?;
        reserve_review_resume(&db, &reviewer.session_id, epoch, false)
    };
    assert!(reserve("blocked", 1)
        .unwrap_err()
        .to_string()
        .contains("task review limit"));
    db.execute("UPDATE trip_review_limits SET delivery_cap=2", [])?;
    assert!(!ordinary_correction_held(&db, "attempt", "code")?);
    reserve("retry", 2)?;
    assert!(!has_capacity(&db, "attempt", 1)?);
    db.execute(
        "UPDATE resume_invocations SET state='proven_nondelivery' WHERE id='retry'",
        [],
    )?;
    assert!(has_capacity(&db, "attempt", 1)?);
    reserve("sent", 3)?;
    db.execute_batch(
        "UPDATE resume_invocations SET state='spawning' WHERE id='sent';
         UPDATE resume_invocations SET state='running' WHERE id='sent';
         UPDATE resume_invocations SET state='delivery_unknown' WHERE id='sent';",
    )?;
    let usage: (i64, i64, i64) = db.query_row(
        "SELECT u.spent,u.reserved,b.spent FROM trip_review_usage u,review_budgets b WHERE b.id='budget'",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(usage, (2, 0, 5));
    db.execute("UPDATE trip_review_limits SET delivery_cap=3", [])?;
    assert!(ordinary_correction_held(&db, "attempt", "code")?);
    assert!(reserve("exhausted", 4)
        .unwrap_err()
        .to_string()
        .contains("review budget"));
    db.execute("UPDATE review_budgets SET extension_allowance=1", [])?;
    reserve("unknown", 5)?;
    db.execute(
        "UPDATE resume_invocations SET state='delivery_unknown' WHERE id='unknown'",
        [],
    )?;
    assert!(!has_capacity(&db, "attempt", 1)?);
    let spent: i64 = db.query_row(
        "SELECT spent FROM review_budgets WHERE id='budget'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(spent, 6);
    db.execute(
        "UPDATE resume_invocations SET prior_transcript_epoch=?1 WHERE resume_ordinal=1",
        [&reviewer.transcript_epoch],
    )?;
    let view =
        crate::workflow::progression::projection(&db, "attempt", &app.store.compatibility_bundles)?;
    assert_eq!(
        view["review_history"][0]["epoch"],
        reviewer.transcript_epoch
    );
    let resumes = view["review_resumes"]
        .as_array()
        .expect("review resume history");
    assert_eq!(resumes.len(), 3);
    assert_eq!(resumes[0]["charged"], false);
    assert_eq!(resumes[1]["charged"], true);
    assert_eq!(resumes[2]["charged"], true);
    assert_eq!(resumes[2]["dedicated"], false);
    drop(db);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}
