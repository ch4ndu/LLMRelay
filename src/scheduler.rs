use crate::domain::{DecisionExplanation, OperationResult};
use crate::store::Store;
use crate::workflow::{start, task_access};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod admission;
pub(crate) mod run_controls;
mod successor;

pub(crate) use admission::read_only_decisions;
#[cfg(test)]
use admission::{reservation_contention, start_was_claimed};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DispatchPlan {
    pub task_id: String,
    pub attempt_id: String,
    pub project_id: String,
    pub repository_identity: String,
    pub repository_path: PathBuf,
    pub base_revision: String,
    pub workspace_id: String,
    pub workspace_path: PathBuf,
    pub state: String,
    pub single_step: bool,
}

#[derive(Clone)]
pub struct Scheduler {
    store: Store,
    worktrees: PathBuf,
    runtime: Option<RuntimeAdmission>,
    pending_adds: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<PendingAdd>>>,
    pub(crate) folders: std::sync::Arc<crate::chat::FolderChecks>,
}

struct PendingAdd {
    plan: DispatchPlan,
    binding: String,
    recovery_only: bool,
}

#[derive(Clone)]
struct RuntimeAdmission {
    hooks: crate::providers::HookAssets,
    role_socket: PathBuf,
    executable: PathBuf,
    compatibility_bundles: std::sync::Arc<crate::provider_compatibility::BundleSet>,
}

pub(crate) struct SchedulerClaimOutcome {
    pub plan: Option<DispatchPlan>,
    pub decision: Option<DecisionExplanation>,
}

#[test]
fn selected_start_requires_the_same_dispatch_and_claim() -> Result<()> {
    let occupied = anyhow::Error::new(crate::workspace::branch::TaskBranchOccupied);
    assert!(reservation_contention(&occupied));
    assert!(!reservation_contention(&anyhow!(occupied.to_string())));
    assert!(!reservation_contention(
        &std::io::Error::other("inspection failed").into()
    ));
    let (root, app, _, _) = crate::server::web_operation_tests::server_test_application();
    let db = app.store.lock()?;
    crate::workflow::record_workspace_dispatch_intent(
        &db,
        "attempt",
        crate::workflow::WorkspaceDispatchIntent::Automatic,
        "start",
        "now",
    )?;
    assert!(!start_was_claimed(&db, "task", "start")?);
    db.execute(
        "INSERT INTO claims(id,task_id,attempt_id,repository_identity,state,created_at,updated_at)
         VALUES('claim','task','attempt','server-boundary-project','released','now','now')",
        [],
    )?;
    assert!(start_was_claimed(&db, "task", "start")?);
    assert!(!start_was_claimed(&db, "other", "start")?);
    assert!(!start_was_claimed(&db, "task", "other")?);
    drop(db);
    let mut writer = app.store.admission_connection()?;
    let collision = Scheduler::admission_step(&mut writer, |tx| -> Result<()> {
        tx.execute(
            "UPDATE tasks SET attention='needs_input' WHERE id='task'",
            [],
        )?;
        Err(crate::workspace::branch::TaskBranchOccupied.into())
    })
    .unwrap_err();
    assert!(reservation_contention(&collision));
    assert!(start_was_claimed(&writer, "task", "start")?);
    assert!(writer.query_row(
        "SELECT attention='none' FROM tasks WHERE id='task'",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    drop(writer);
    drop(app);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

impl Scheduler {
    pub fn new(store: Store, artifacts: PathBuf) -> Self {
        Self {
            store,
            worktrees: artifacts.join("worktrees"),
            runtime: None,
            pending_adds: Default::default(),
            folders: Default::default(),
        }
    }

    pub fn with_runtime(
        mut self,
        hooks: crate::providers::HookAssets,
        role_socket: PathBuf,
        executable: PathBuf,
    ) -> Self {
        self.runtime = Some(RuntimeAdmission {
            hooks,
            role_socket,
            executable,
            compatibility_bundles: self.store.compatibility_bundles.clone(),
        });
        self
    }

    fn add_binding(
        &self,
        plan: &DispatchPlan,
        repo: &crate::workspace::RepositoryInfo,
    ) -> Result<String> {
        let db = self.store.admission_connection()?;
        let tx = db.unchecked_transaction()?;
        self.store.cleanup.running()?;
        crate::workflow::require_supported_attempt_execution(&tx, &plan.attempt_id)?;
        if start::workspace_held(&tx, &plan.attempt_id, &plan.workspace_id)?
            || !task_access::dispatch_allowed_in(&tx, &plan.attempt_id)?
        {
            bail!("Workspace preparation is on hold.")
        }
        let schedule = self
            .store
            .require_schedule_preparation_in(&tx, &plan.attempt_id)?;
        let row: String = tx.query_row(
            "SELECT json_array(c.id,w.policy_json,t.version,p.version,o.generation,
                     a.scope_hash,a.configuration_hash,c.created_at,w.created_at)
             FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
             JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
             JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=w.id AND o.task_id=t.id
             WHERE w.id=?1 AND w.path=?2 AND w.base_revision=?3 AND w.worktree_head=?3
               AND a.id=?4 AND a.base_revision=?3 AND t.id=?5 AND p.id=?6 AND p.repository_path=?7
               AND p.repository_identity=?8 AND w.repository_identity=?8 AND c.repository_identity=?8
               AND t.lifecycle='in_progress' AND t.archived_at IS NULL AND t.attention='none'
               AND w.state='reserved' AND a.status='workspace_reserved' AND c.state='reserved'
               AND o.state='reserved' AND o.head=?3
               AND NOT EXISTS(SELECT 1 FROM delivery_workspaces WHERE workspace_id=w.id)
               AND NOT EXISTS(SELECT 1 FROM role_generations WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
                   AND state IN ('requested','draining'))
               AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id
                   AND state='attention_required')",
            params![plan.workspace_id,plan.workspace_path.to_str(),plan.base_revision,
                plan.attempt_id,plan.task_id,plan.project_id,repo.root.to_str(),repo.identity],
            |row| row.get(0),
        )?;
        crate::store::json_hash(&(
            plan,
            row,
            schedule,
            crate::workspace::checkout_identity(repo)?,
        ))
    }

    fn resume_add(&self) -> Result<Option<DispatchPlan>> {
        let queue = || {
            self.pending_adds
                .lock()
                .map_err(|_| anyhow!("Workspace wait is unavailable"))
        };
        let Some(mut pending) = queue()?.pop_front() else {
            return Ok(None);
        };
        // Only the thread holding this entry may continue. Keep the proof
        // through fallible reads, but revoke permission before any Git effect.
        let result = (|| {
            let plan = &pending.plan;
            {
                let db = self.store.lock()?;
                if crate::workflow::end::blocks_attempt(&db, &plan.attempt_id)?
                    || !db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM workspaces w
                        JOIN attempts a ON a.id=w.attempt_id JOIN claims c ON c.attempt_id=a.id
                        WHERE a.id=?1 AND w.id=?2 AND a.status='workspace_reserved'
                        AND w.state='reserved' AND c.state='reserved')",
                        params![plan.attempt_id, plan.workspace_id],
                        |r| r.get::<_, bool>(0),
                    )?
                {
                    return Ok(Some(None));
                }
            }
            if pending.recovery_only {
                record_workspace_reservation_recovery(
                    &self.store,
                    &plan.attempt_id,
                    &plan.workspace_id,
                    "Workspace creation could not be confirmed. Check recovery.",
                    serde_json::json!({"stage":"worktree_create"}),
                )?;
                return Ok(Some(None));
            }
            let _guard = match self.store.cleanup.prepare(&plan.repository_identity) {
                Ok(Some(guard)) => guard,
                Ok(None) => return Ok(None),
                Err(error) => return self.fail_claim(plan, "Check the reserved project folder.",
                    serde_json::json!({"stage":"repository_identity","error":error.to_string()})).map(Some),
            };
            self.create_workspace(
                plan.clone(),
                Some(&pending.binding),
                &mut pending.recovery_only,
            )
            .map(Some)
        })();
        match result {
            Ok(Some(plan)) => Ok(plan),
            retry => {
                queue()?.push_back(pending);
                retry.map(|_| None)
            }
        }
    }

    fn create_workspace(
        &self,
        mut plan: DispatchPlan,
        resume: Option<&str>,
        effect: &mut bool,
    ) -> Result<Option<DispatchPlan>> {
        let _preparation = self.store.root_preparation_guard()?;
        let policy: serde_json::Value = {
            let connection = self.store.lock()?;
            if crate::workflow::end::blocks_attempt(&connection, &plan.attempt_id)? {
                return Ok(None);
            }
            let json: String = connection.query_row(
                "SELECT w.policy_json FROM workspaces w JOIN claims c ON c.attempt_id=w.attempt_id
                 JOIN attempts a ON a.id=w.attempt_id
                 WHERE w.id=?1 AND w.attempt_id=?2 AND a.task_id=?3 AND w.path=?4
                   AND w.repository_identity=?5 AND c.repository_identity=w.repository_identity
                   AND w.state='reserved' AND c.state='reserved' AND a.status='workspace_reserved'",
                params![
                    plan.workspace_id,
                    plan.attempt_id,
                    plan.task_id,
                    plan.workspace_path.to_string_lossy(),
                    plan.repository_identity
                ],
                |row| row.get(0),
            )?;
            serde_json::from_str(&json)?
        };
        let main_checkout =
            crate::workspace::policy_mode(&policy)? == crate::domain::WorkspaceMode::MainCheckout;
        let authorization = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            crate::workflow::validate_workspace_checkout(&connection, &plan.task_id, &policy)
        };
        if let Err(error) = authorization {
            return self.fail_claim(
                &plan,
                &format!("Checkout preparation needs authorization: {error:#}"),
                serde_json::json!({"stage":"checkout_authorization","error":format!("{error:#}")}),
            );
        }
        let repository = match crate::workspace::inspect_for_registration(&plan.repository_path) {
            Ok(repository) => repository,
            Err(_) => {
                return self.fail_claim(
                    &plan,
                    "Check the registered project folder and retry workspace preparation.",
                    serde_json::json!({
                        "stage":"repository_inspection",
                        "repository_path":plan.repository_path,
                        "worktree_path":plan.workspace_path,
                        "worktree_path_exists":plan.workspace_path.exists(),
                    }),
                );
            }
        };
        if repository.identity != plan.repository_identity {
            return self.fail_claim(
                &plan,
                "The repository identity changed after reservation. Verify the project folder before retrying.",
                serde_json::json!({
                    "stage":"repository_identity",
                    "repository_path":repository.root,
                    "expected_repository_identity":plan.repository_identity,
                    "observed_repository_identity":repository.identity,
                    "expected_base_revision":plan.base_revision,
                    "observed_base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                }),
            );
        }
        let pin = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            crate::workspace::branch::before_materialization(&connection, &plan.attempt_id)
                .and_then(|_| {
                    if resume.is_some() {
                        Ok(())
                    } else {
                        crate::workspace::reservation::materialize_input(
                            &connection,
                            &plan.attempt_id,
                        )
                    }
                })
                .and_then(|_| crate::workspace::reservation::pinned(&connection, &plan.attempt_id))
        };
        let separate = matches!(&pin, Ok(Some(_)));
        let hold = match &pin {
            Ok(Some(base)) if !main_checkout && base == &plan.base_revision => None,
            Ok(None) if repository.head == plan.base_revision => None,
            Ok(None) => Some((
                "repository_base_revision",
                "registered base revision drifted before dispatch",
            )),
            Ok(Some(_)) => Some((
                "repository_base_revision",
                "Check the reserved commit and workspace choice before retrying.",
            )),
            Err(error) => Some(reservation_hold(error)),
        };
        if let Some((stage, reason)) = hold {
            return self.fail_claim(
                &plan,
                reason,
                serde_json::json!({
                    "stage":stage,
                    "repository_path":repository.root,
                    "repository_identity":repository.identity,
                    "expected_repository_identity":plan.repository_identity,
                    "expected_base_revision":plan.base_revision,
                    "observed_base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                }),
            );
        }
        let dependencies = {
            let connection = self.store.admission_connection()?;
            Self::validate_dependencies(
                &connection,
                &plan.task_id,
                &repository,
                &plan.base_revision,
                true,
            )
        };
        if let Err(error) = dependencies {
            return self.release_claim(
                &plan,
                &format!("dependency integration became stale: {error:#}"),
            );
        }
        if resume.is_some() && !separate {
            return self.fail_claim(
                &plan,
                "The workspace reservation changed. Check recovery.",
                serde_json::json!({"stage":"worktree_create"}),
            );
        }
        let binding = if separate {
            let current = self.add_binding(&plan, &repository).ok();
            if resume.is_some()
                && (current.as_deref() != resume
                    || crate::workspace::branch::unregistered(&repository, &plan.workspace_path)
                        .is_err()
                    || self.store.cleanup.running().is_err())
            {
                return self.fail_claim(
                    &plan,
                    "The reserved workspace changed. Check recovery.",
                    serde_json::json!({"stage":"worktree_create"}),
                );
            }
            current
        } else {
            None
        };
        *effect = true;
        let prepared = if separate {
            crate::workspace::create_worktree(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                false,
            )
        } else {
            crate::workspace::prepare(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                &policy,
            )
        };
        if prepared
            .as_ref()
            .is_err_and(|error| error.is::<crate::workspace::BeforeAddBusy>())
        {
            if let Some(binding) = binding.filter(|saved| {
                crate::workspace::branch::unregistered(&repository, &plan.workspace_path).is_ok()
                    && self
                        .add_binding(&plan, &repository)
                        .is_ok_and(|current| &current == saved)
            }) {
                self.pending_adds
                    .lock()
                    .map_err(|_| anyhow!("Workspace wait is unavailable"))?
                    .push_back(PendingAdd {
                        plan,
                        binding,
                        recovery_only: false,
                    });
                return Ok(None);
            }
        }
        if let Err(error) = prepared
            .and_then(|_| crate::workspace::branch::stage(&self.store, &plan.attempt_id, true))
        {
            if main_checkout {
                return self.fail_claim(&plan, &format!("Main checkout preparation was held: {error:#}"),
                    serde_json::json!({"stage":"main_checkout_preparation","error":format!("{error:#}")}));
            }
            record_workspace_reservation_recovery(
                &self.store,
                &plan.attempt_id,
                &plan.workspace_id,
                &format!("worktree creation outcome requires recovery: {error:#}"),
                serde_json::json!({
                    "stage":"worktree_create",
                    "path_exists":plan.workspace_path.exists(),
                    "error":format!("{error:#}"),
                }),
            )?;
            bail!("worktree creation outcome requires recovery: {error:#}")
        }
        let baseline = if main_checkout {
            let artifacts = self
                .worktrees
                .parent()
                .ok_or_else(|| anyhow!("workspace artifacts parent"))?;
            match crate::review::ReviewService::new(self.store.clone(), artifacts.to_path_buf())
                .capture_workspace_baseline(&plan.attempt_id, &plan.workspace_id)
            {
                Ok(manifest) => Some(manifest),
                Err(error) => return self.fail_claim(
                    &plan,
                    &format!("Starting snapshot preparation was held: {error:#}"),
                    serde_json::json!({"stage":"baseline_snapshot","error":format!("{error:#}")}),
                ),
            }
        } else {
            None
        };
        let trip_policy = {
            let connection = self.store.lock()?;
            crate::workflow::attempt_family(&connection, &plan.attempt_id)?
                == crate::domain::WorkflowFamily::Trip
        };
        let materialized = if trip_policy {
            crate::trip::materialize_project_policy(
                &self.store,
                &plan.attempt_id,
                &plan.workspace_path,
            )
            .map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = materialized {
            return self.fail_claim(
                &plan,
                &format!("TRIP policy materialization requires recovery: {error:#}"),
                serde_json::json!({
                    "stage":"policy_materialization",
                    "repository_path":repository.root,
                    "repository_identity":repository.identity,
                    "base_revision":repository.head,
                    "worktree_path":plan.workspace_path,
                    "worktree_path_exists":plan.workspace_path.exists(),
                    "error":format!("{error:#}"),
                }),
            );
        }
        if let Some(baseline) = baseline {
            let unchanged = crate::workspace::prepare(
                &repository,
                &plan.workspace_path,
                &plan.base_revision,
                &policy,
            )
            .and_then(|()| crate::snapshot::verify_materialized(&baseline, &plan.workspace_path));
            if !matches!(unchanged, Ok(true)) {
                return self.fail_claim(&plan,
                    "The checkout changed before preparation could finish. Finish external edits, then retry preparation; no checkout files were reset or removed.",
                    serde_json::json!({"stage":"baseline_verification","observation":format!("{unchanged:?}")}));
            }
        }
        if let Err(error) = crate::workspace::setup::prepare(&self.store, &plan.attempt_id) {
            return self.fail_claim(
                &plan,
                &error.to_string(),
                serde_json::json!({"stage":"workspace_setup"}),
            );
        }
        let setup_binding = crate::workspace::setup::ready_binding(&self.store, &plan.attempt_id)?;
        let lessons = crate::ledger::prepare_lessons(
            &self.store,
            &plan.attempt_id,
            crate::ledger::lesson_deadline(),
        );
        let replay =
            match successor::prepare(&self.store, &plan.attempt_id, &mut successor::Mode::Create) {
                Ok(replay) => replay,
                Err(error) if error.is::<successor::RemoteRequired>() => {
                    record_workspace_reservation_recovery(
                        &self.store,
                        &plan.attempt_id,
                        &plan.workspace_id,
                        &error.to_string(),
                        serde_json::json!({"stage":"replacement_remote"}),
                    )?;
                    return Ok(None);
                }
                Err(error) => {
                    return self.fail_claim(
                        &plan,
                        &error.to_string(),
                        serde_json::json!({"stage":"replacement_files"}),
                    );
                }
            };
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.admission_connection()?;
        let transaction =
            connection.transaction_with_behavior(successor::publication(replay.as_ref()))?;
        let workspace_started = std::time::Instant::now();
        let policy_json: String = transaction.query_row(
            "SELECT policy_json FROM workspaces WHERE id=?1 AND attempt_id=?2 AND repository_identity=?3
             AND path=?4 AND base_revision=?5 AND state='reserved'",
            params![plan.workspace_id, plan.attempt_id,plan.repository_identity,
                plan.workspace_path.to_string_lossy(),plan.base_revision],
            |row| row.get(0),
        )?;
        crate::workflow::validate_workspace_checkout(
            &transaction,
            &plan.task_id,
            &serde_json::from_str(&policy_json)?,
        )?;
        if main_checkout
            && transaction.query_row(
                crate::review::ACTIVE_WRITER_SQL,
                params![plan.attempt_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            bail!("A writer became active before Main checkout preparation was published")
        }
        if trip_policy {
            crate::trip::validate_materialized_policy(&policy_json)?;
        }
        // The grant can be revoked while the worktree is prepared outside the transaction.
        if crate::workspace::reservation::setup_binding(&transaction, &plan.attempt_id)?
            != setup_binding
        {
            bail!("Workspace setup changed before publication.");
        }
        let held = plan.single_step
            || (replay.is_none()
                && !task_access::dispatch_allowed_in(&transaction, &plan.attempt_id)?)
            || start::workspace_held(&transaction, &plan.attempt_id, &plan.workspace_id)?;
        successor::publish(&transaction, &plan.attempt_id, &plan.workspace_id, replay)?;
        let workspace_changed = transaction.execute(
            "UPDATE workspaces SET state='ready',updated_at=?1 WHERE id=?2 AND attempt_id=?3 AND state='reserved'",
            params![now, plan.workspace_id, plan.attempt_id],
        )?;
        let claim_changed = transaction.execute(
            "UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2 AND state='reserved'",
            params![now, plan.attempt_id],
        )?;
        let attempt_changed = transaction.execute(
            "UPDATE attempts SET status=?1,updated_at=?2 WHERE id=?3 AND status='workspace_reserved'",
            params![
                if held { "held" } else { "running" },
                now,
                plan.attempt_id
            ],
        )?;
        if workspace_changed != 1 || claim_changed != 1 || attempt_changed != 1 {
            bail!("workspace claim tuple changed before atomic publication")
        }
        if held && !crate::workflow::end::blocks_attempt(&transaction, &plan.attempt_id)? {
            let task_changed = transaction.execute(
                "UPDATE tasks SET attention='paused',version=version+1,updated_at=?1 WHERE id=?2 AND lifecycle NOT IN ('done','cancelled')",
                params![now, plan.task_id],
            )?;
            if task_changed != 1 {
                bail!("held task changed before atomic workspace publication")
            }
        }
        let workspace_elapsed = workspace_started.elapsed();
        crate::ledger::publish_workspace_lessons(
            &transaction,
            &plan.attempt_id,
            lessons,
            workspace_elapsed,
        )?;
        transaction.commit()?;
        plan.state = if held { "ready_held" } else { "ready" }.into();
        Ok(Some(plan))
    }

    pub(crate) fn validate_dependencies(
        connection: &Connection,
        task_id: &str,
        repository: &crate::workspace::RepositoryInfo,
        base: &str,
        record: bool,
    ) -> Result<()> {
        let mut statement = connection.prepare(
            "SELECT d.depends_on_task_id,d.integration_commit,d.integration_manifest_hash,
                    s.manifest_json,s.id,s.manifest_hash
             FROM task_dependencies d
             JOIN attempts a ON a.id=(SELECT accepted.id FROM attempts accepted
               WHERE accepted.task_id=d.depends_on_task_id AND accepted.status='done'
                 AND accepted.accepted_snapshot_id IS NOT NULL
               ORDER BY accepted.created_at DESC,accepted.rowid DESC LIMIT 1)
             LEFT JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.complete=1
             WHERE d.task_id=?1",
        )?;
        let rows = statement
            .query_map(params![task_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        for (depends_on, recorded_commit, expected_hash, manifest_json, snapshot, accepted_hash) in
            rows
        {
            let (Some(manifest_json), Some(snapshot), Some(accepted_hash)) =
                (manifest_json, snapshot, accepted_hash)
            else {
                bail!("The accepted dependency snapshot is missing or incomplete. Review the dependency before starting again.")
            };
            let manifest: crate::snapshot::SnapshotManifest = serde_json::from_str(&manifest_json)?;
            let observed_hash = crate::store::json_hash(&manifest)?;
            if observed_hash != accepted_hash
                || manifest.repository_identity != repository.identity
                || expected_hash
                    .as_deref()
                    .is_some_and(|value| value != observed_hash)
            {
                bail!("accepted dependency snapshot changed")
            }
            if crate::delivery::dependencies::verified(
                connection,
                repository,
                &snapshot,
                &observed_hash,
                base,
            )?
            .is_some()
            {
                if let Some(commit) = recorded_commit.as_deref() {
                    if !crate::workspace::is_ancestor(repository, commit, base)? {
                        bail!("The confirmed integration is outside the selected branch.");
                    }
                    crate::delivery::dependencies::verified(
                        connection,
                        repository,
                        &snapshot,
                        &observed_hash,
                        commit,
                    )?;
                }
                continue;
            }
            let automatic = recorded_commit.is_none();
            let commit = match recorded_commit {
                Some(commit) => commit,
                None => crate::snapshot::clean_candidate_commit(repository, &manifest)?
                    .ok_or_else(|| {
                        anyhow!("dirty dependency requires an explicit integration commit")
                    })?,
            };
            if !crate::workspace::is_ancestor(repository, &commit, base)? {
                bail!("integration commit {commit} is not in current base")
            }
            crate::snapshot::verify_integration(repository, &manifest, &commit)?;
            if commit != base {
                crate::snapshot::verify_integration(repository, &manifest, base)?;
            }
            if automatic && record {
                let changed = connection.execute(
                    "UPDATE task_dependencies SET integration_commit=?1,integration_manifest_hash=?2,
                       verified_at=?3,verification_json=?4
                     WHERE task_id=?5 AND depends_on_task_id=?6 AND integration_commit IS NULL
                       AND integration_manifest_hash IS NULL AND EXISTS(
                         SELECT 1 FROM snapshots s JOIN attempts a ON a.accepted_snapshot_id=s.id
                         WHERE a.id=(SELECT id FROM attempts WHERE task_id=?6 AND status='done'
                           AND accepted_snapshot_id IS NOT NULL ORDER BY created_at DESC,rowid DESC LIMIT 1)
                           AND s.attempt_id=a.id AND s.complete=1 AND s.manifest_json=?7
                           AND s.id=?8 AND s.manifest_hash=?2
                           AND EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
                             WHERE t.id=?5 AND p.repository_identity=?9))",
                    params![
                        commit,
                        observed_hash,
                        Utc::now().to_rfc3339(),
                        serde_json::json!({"automatic":"clean_candidate_ancestry",
                            "candidate_head":commit,"repository_identity":repository.identity}).to_string(),
                        task_id,
                        depends_on,
                        manifest_json,
                        snapshot,
                        repository.identity
                    ],
                )?;
                if changed != 1 {
                    bail!("Dependency integration changed during verification. Review the dependency before starting again.")
                }
            } else if !automatic && expected_hash.is_none() {
                bail!("Recorded dependency integration has no accepted manifest. Record integration again.")
            }
        }
        Ok(())
    }

    pub(crate) fn release_claim(
        &self,
        plan: &DispatchPlan,
        reason: &str,
    ) -> Result<Option<DispatchPlan>> {
        if crate::delivery::target::materialize::activation::linked(
            &*self.store.lock()?,
            &plan.attempt_id,
        )? {
            return self.fail_claim(
                plan,
                reason,
                serde_json::json!({"stage":"replacement_reservation"}),
            );
        }
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        transaction.execute(
            "UPDATE claims SET state='failed',updated_at=?1 WHERE attempt_id=?2",
            params![now, plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE workspaces SET state='failed',updated_at=?1 WHERE attempt_id=?2",
            params![now, plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE task_branch_owners SET state='retained'
            WHERE attempt_id=?1 AND state='reserved'",
            [&plan.attempt_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET status='failed',updated_at=?1 WHERE id=?2",
            params![now, plan.attempt_id],
        )?;
        // Both Full access and Start are spent even if workspace preparation fails.
        let one_shot: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_access_grants WHERE attempt_id=?1)
             OR EXISTS(SELECT 1 FROM audit_events e JOIN operation_receipts r ON r.operation_id=e.operation_id
                WHERE e.entity_kind='attempt' AND e.entity_id=?1 AND e.event_code='workspace.dispatch_intent'
                  AND ((r.actor_key='human_control' AND r.operation_kind='human_command')
                    OR (r.operation_kind='mobile_companion' AND r.actor_key GLOB 'mobile-start:*'
                      AND r.actor_key=json_extract(r.result_json,'$.detail.mobile.actor')
                      AND json_extract(r.result_json,'$.detail.mobile.key.feature')='start'
                      AND json_extract(r.result_json,'$.detail.mobile.key.target.task')=?2
                      AND json_extract(r.result_json,'$.detail.mobile.marker.kind')='start'
                      AND json_extract(r.result_json,'$.detail.start_id')=e.operation_id))
                  AND json_extract(r.result_json,'$.entity_id')=?2
                  AND json_extract(r.result_json,'$.state')='start_requested')",
            params![plan.attempt_id, plan.task_id],
            |row| row.get(0),
        )?;
        transaction.execute(
            "UPDATE tasks SET lifecycle=?3,attention='blocked',version=version+1,updated_at=?1,
                ready_at=CASE WHEN ?3='ready' THEN ready_at END WHERE id=?2",
            params![
                now,
                plan.task_id,
                if one_shot { "backlog" } else { "ready" }
            ],
        )?;
        transaction.commit()?;
        bail!("{reason}")
    }

    fn fail_claim(
        &self,
        plan: &DispatchPlan,
        reason: &str,
        observation: serde_json::Value,
    ) -> Result<Option<DispatchPlan>> {
        record_workspace_reservation_recovery(
            &self.store,
            &plan.attempt_id,
            &plan.workspace_id,
            reason,
            observation,
        )?;
        bail!("{reason}")
    }

    pub fn reconcile_unknown(&self) -> Result<Vec<String>> {
        let connection = self.store.lock()?;
        // An unfinished rework child's workspace belongs to `prepare_rework`:
        // its claim stays with the parent until that path transfers it.
        let mut statement = connection.prepare(
            "SELECT w.id,w.path,w.base_revision,w.repository_identity,w.attempt_id,w.policy_json,
                    EXISTS(SELECT 1 FROM claims c WHERE c.attempt_id=a.id)
             FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             WHERE p.internal_purpose IS NULL AND a.setup_operation_id IS NULL
               AND (w.state IN ('reserved','unknown','recovery_required')
                    OR (w.state='ready' AND a.status='workspace_reserved'))
               AND a.status NOT IN ('cancelled','done','failed')
               AND t.lifecycle NOT IN ('done','cancelled','ending')
               AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=a.id)
               AND NOT EXISTS(SELECT 1 FROM rework_intents ri WHERE ri.new_attempt_id=w.attempt_id
                 AND ri.state NOT IN ('completed','cancelled'))",
        )?;
        let rows = statement
            .query_map([], |row| {
                let policy_json = match row.get_ref(5)? {
                    rusqlite::types::ValueRef::Text(bytes) => std::str::from_utf8(bytes)
                        .map(str::to_owned)
                        .map_err(|error| anyhow!("workspace policy is not valid UTF-8: {error}")),
                    value => Err(anyhow!(
                        "workspace policy has SQLite type {}, expected TEXT",
                        value.data_type()
                    )),
                };
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    policy_json,
                    row.get::<_, bool>(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(statement);
        drop(connection);
        let mut recovered = Vec::new();
        for (workspace, path, base, identity, attempt, policy_json, has_claim) in rows {
            if !has_claim && fence_workspace_without_claim(&self.store, &attempt, &workspace)? {
                continue;
            }
            let policy = policy_json.and_then(|raw| {
                let policy = serde_json::from_str(&raw)?;
                Ok((raw, crate::workspace::policy_mode(&policy)?))
            });
            let (policy_json, mode) = match policy {
                Ok(policy) => policy,
                Err(error) => {
                    record_workspace_reservation_recovery(
                        &self.store,
                        &attempt,
                        &workspace,
                        &format!("Startup could not read the recorded workspace policy: {error:#}"),
                        serde_json::json!({"stage":"startup_policy"}),
                    )?;
                    continue;
                }
            };
            if mode == crate::domain::WorkspaceMode::MainCheckout {
                match promote_workspace_reservation(&self.store, &workspace, &attempt) {
                    Ok(true) => recovered.push(attempt),
                    Ok(false) => {}
                    Err(error) => {
                        let error = local_workspace_recovery_error(error)?;
                        record_workspace_reservation_recovery(
                            &self.store,
                            &attempt,
                            &workspace,
                            &format!("Main checkout preparation needs recovery: {error:#}. The checkout was left unchanged."),
                            serde_json::json!({"stage":"main_checkout_startup","workspace_ownership":"borrowed_checkout"}),
                        )?;
                    }
                }
                continue;
            }
            {
                let mut connection = self.store.lock()?;
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // A generic recovery record would fence the receipt's explicit migration recovery.
                if crate::trip::pending_attempt_migration(&tx, &attempt)?.is_some() {
                    let now = Utc::now().to_rfc3339();
                    tx.execute(
                        "UPDATE workspaces SET state='recovery_required',updated_at=?1
                         WHERE id=?2 AND attempt_id=?3 AND state IN ('reserved','recovery_required')",
                        params![now,workspace,attempt],
                    )?;
                    tx.execute(
                        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
                        params![now, attempt],
                    )?;
                    tx.execute(
                        "UPDATE tasks SET attention='needs_recovery',updated_at=?1
                         WHERE id=(SELECT task_id FROM attempts WHERE id=?2)",
                        params![now, attempt],
                    )?;
                    tx.commit()?;
                    continue;
                }
            }
            if std::fs::symlink_metadata(&path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && lost_owned_workspace(&*self.store.lock()?, &attempt)?
            {
                record_workspace_reservation_recovery(
                    &self.store,
                    &attempt,
                    &workspace,
                    LOST_WORKSPACE,
                    serde_json::json!({"stage":"startup_missing_owned_workspace","path_exists":false}),
                )?;
                continue;
            }
            let observed = if std::path::Path::new(&path).exists() {
                crate::workspace::inspect_for_registration(std::path::Path::new(&path))
                    .map(|repo| {
                        serde_json::json!({
                            "path_exists":true,
                            "repository_identity":repo.identity,
                            "head":repo.head,
                        })
                    })
                    .unwrap_or_else(|error| {
                        serde_json::json!({
                            "path_exists":true,"inspection_error":format!("{error:#}"),
                        })
                    })
            } else {
                serde_json::json!({"path_exists":false})
            };
            let valid = observed
                .get("repository_identity")
                .and_then(serde_json::Value::as_str)
                == Some(identity.as_str())
                && observed.get("head").and_then(serde_json::Value::as_str) == Some(base.as_str());
            let policy_validation = {
                let connection = self.store.lock()?;
                validate_workspace_recovery_policy(&connection, &attempt, &policy_json)
            }
            .and_then(|()| crate::workspace::require_no_gitlinks(Path::new(&path), &[&base]));
            let policy_error = match policy_validation {
                Ok(()) if valid => {
                    match promote_workspace_reservation(&self.store, &workspace, &attempt) {
                        Ok(true) => {
                            recovered.push(attempt);
                            continue;
                        }
                        Ok(false) => continue,
                        Err(error) if error.is::<successor::RemoteRequired>() => {
                            record_workspace_reservation_recovery(
                                &self.store,
                                &attempt,
                                &workspace,
                                &error.to_string(),
                                serde_json::json!({"stage":"replacement_remote"}),
                            )?;
                            continue;
                        }
                        Err(error) => {
                            let error = local_workspace_recovery_error(error)?;
                            Some(format!("{error:#}"))
                        }
                    }
                }
                Ok(()) => None,
                Err(error) => {
                    let error = local_workspace_recovery_error(error)?;
                    Some(format!("{error:#}"))
                }
            };
            record_workspace_reservation_recovery(
                &self.store,
                &attempt,
                &workspace,
                "startup reconciliation could not prove the recorded workspace tuple",
                serde_json::json!({"filesystem":observed,"policy_error":policy_error}),
            )?;
        }
        Ok(recovered)
    }

    pub(crate) fn retry_workspace_reservation(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
    ) -> Result<OperationResult> {
        self.retry_workspace_reservation_inner(
            operation_id,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
            || {},
        )
    }

    #[doc(hidden)]
    pub fn synthetic_workspace_retry_interleaving_for_tests(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
        before_promotion: impl FnOnce(),
    ) -> Result<OperationResult> {
        if !self.store.compatibility_bundles.is_synthetic() {
            bail!("synthetic workspace recovery interleaving is unavailable in production")
        }
        self.retry_workspace_reservation_inner(
            operation_id,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
            before_promotion,
        )
    }

    fn retry_workspace_reservation_inner(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
        before_promotion: impl FnOnce(),
    ) -> Result<OperationResult> {
        {
            let connection = self.store.lock()?;
            crate::workflow::require_supported_attempt_execution(&connection, attempt_id)?;
        }
        let preparation_guard = self.store.try_root_preparation_guard()?;
        let request = serde_json::json!({
            "operation":"retry_workspace_reservation","task_id":task_id,
            "attempt_id":attempt_id,"workspace_id":workspace_id,
            "expected_version":expected_version,
        });
        let request_hash = crate::store::json_hash(&request)?;
        {
            let connection = self.store.lock()?;
            let policy_json: Option<String> = connection
                .query_row(
                    "SELECT policy_json FROM workspaces WHERE id=?1",
                    params![workspace_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(policy_json) = policy_json {
                if crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
                    == crate::domain::WorkspaceMode::MainCheckout
                {
                    let policy: serde_json::Value = serde_json::from_str(&policy_json)?;
                    crate::workflow::validate_workspace_checkout(&connection, task_id, &policy)?;
                }
            }
        }
        let identity: String = self.store.lock()?.query_row(
            "SELECT repository_identity FROM workspaces WHERE id=?1 AND attempt_id=?2",
            params![workspace_id, attempt_id],
            |row| row.get(0),
        )?;
        let repository_guard = self
            .store
            .cleanup
            .prepare(&identity)?
            .context(crate::workspace::cleanup::WAIT)?;
        let Some(tuple) = reserve_workspace_recovery_operation(
            &self.store,
            operation_id,
            "retry_workspace_reservation",
            &request_hash,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?
        else {
            return self
                .store
                .operation_receipt(
                    operation_id,
                    "human_control",
                    "workspace_recovery",
                    &request_hash,
                )?
                .map(serde_json::from_value)
                .transpose()?
                .ok_or_else(|| anyhow!("workspace recovery receipt disappeared"));
        };
        let pin = {
            let reader = self.store.independent_reader()?;
            let connection = reader.lock()?;
            let absent = std::fs::symlink_metadata(&tuple.workspace_path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            let prepare = if absent && lost_owned_workspace(&connection, attempt_id)? {
                Err(anyhow!(LOST_WORKSPACE))
            } else {
                crate::workspace::branch::verify_fresh_recovery(&connection, attempt_id).and_then(
                    |()| {
                        if absent {
                            crate::workspace::reservation::materialize_input(
                                &connection,
                                attempt_id,
                            )?;
                        }
                        Ok(())
                    },
                )
            };
            prepare.and_then(|_| crate::workspace::reservation::pinned(&connection, attempt_id))
        };
        let source = crate::workspace::inspect_for_registration(&tuple.repository_path);
        let source_ok = source.as_ref().is_ok_and(|repository| {
            repository.identity == tuple.repository_identity
                && pin.as_ref().is_ok_and(|base| {
                    base.as_ref().unwrap_or(&repository.head) == &tuple.base_revision
                })
        });
        if !source_ok {
            let reason = match (source, pin) {
                (Err(error), _) => format!("registered repository inspection failed: {error:#}"),
                (Ok(repo), Err(_)) if tuple.workspace_path.canonicalize().is_ok_and(|path| path==repo.root)
                    && crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)? =>
                    "This task requires its separate isolated worktree. The Original folder cannot replace it.".to_owned(),
                (_, Err(error)) => format!("The reserved workspace could not be verified: {error:#}"),
                _ => "registered repository identity or base revision changed".to_owned(),
            };
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &reason,
                serde_json::json!({"stage":"retry_source_reinspection","reason":reason}),
            );
        }
        let repository = source.expect("source inspection was checked");
        if matches!(pin, Ok(Some(_))) {
            let dependencies = {
                let reader = self.store.independent_reader()?;
                let connection = reader.lock()?;
                Self::validate_dependencies(
                    &connection,
                    task_id,
                    &repository,
                    &tuple.base_revision,
                    false,
                )
            };
            if dependencies.is_err() {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "Could not verify dependency changes in the reserved input. Review the dependencies before retrying.",
                    serde_json::json!({"stage":"retry_dependency_validation"}),
                );
            }
        }
        let recovery_policy = (|| -> Result<(String, bool, bool)> {
            let connection = self.store.lock()?;
            let policy_json: String = connection.query_row(
                "SELECT policy_json FROM workspaces WHERE id=?1",
                params![workspace_id],
                |row| row.get(0),
            )?;
            let main = crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
                == crate::domain::WorkspaceMode::MainCheckout;
            let single_agent = crate::workflow::attempt_family(&connection, attempt_id)?
                == crate::domain::WorkflowFamily::SingleAgent;
            Ok((policy_json, main, single_agent))
        })();
        let (policy_json, main, single_agent) = match recovery_policy {
            Ok(policy) => policy,
            Err(error) => {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Workspace preparation policy could not be read: {error:#}"),
                    serde_json::json!({"stage":"retry_policy"}),
                );
            }
        };
        let control_validation = {
            let connection = self.store.lock()?;
            require_workspace_recovery_without_cancellation(&connection, attempt_id)
        };
        if let Err(error) = control_validation {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &error.to_string(),
                serde_json::json!({"stage":"retry_pending_cancellation"}),
            );
        }
        if single_agent {
            let validation = {
                let reader = self.store.independent_reader()?;
                let connection = reader.lock()?;
                crate::workflow::require_single_agent_workspace_recovery(&connection, attempt_id)
            };
            if let Err(error) = validation {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Single agent preparation cannot be restored safely: {error:#}"),
                    serde_json::json!({"stage":"retry_single_agent_authority","error":format!("{error:#}")}),
                );
            }
        }
        if main {
            let preparation = validate_borrowed_reservation(&self.store, attempt_id, &policy_json)
                .and_then(|()| {
                    if !single_agent {
                        crate::trip::materialize_project_policy(
                            &self.store,
                            attempt_id,
                            &tuple.workspace_path,
                        )?;
                    }
                    Ok(())
                });
            if let Err(error) = preparation {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Main preparation cannot be restored safely: {error:#}"),
                    serde_json::json!({"borrowed_checkout_unchanged":true}),
                );
            }
        } else {
            let observed = inspect_workspace_tuple(&tuple);
            let valid_existing = observed
                .get("repository_identity")
                .and_then(serde_json::Value::as_str)
                == Some(tuple.repository_identity.as_str())
                && observed.get("head").and_then(serde_json::Value::as_str)
                    == Some(tuple.base_revision.as_str());
            let fresh = std::fs::symlink_metadata(&tuple.workspace_path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
            if fresh {
                let reader = self.store.independent_reader()?;
                if lost_owned_workspace(&*reader.lock()?, attempt_id)? {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        LOST_WORKSPACE,
                        serde_json::json!({"stage":"retry_missing_owned_workspace"}),
                    );
                }
                crate::workspace::branch::before_materialization(&*reader.lock()?, attempt_id)?;
                let inspect_editor = repository.head == tuple.base_revision
                    && !crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)?;
                if let Err(error) = crate::workspace::create_worktree(
                    &repository,
                    &tuple.workspace_path,
                    &tuple.base_revision,
                    inspect_editor,
                ) {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        &format!(
                            "explicit worktree retry could not establish an exact outcome: {error:#}"
                        ),
                        serde_json::json!({"stage":"retry_worktree_create","error":format!("{error:#}"),"before":observed}),
                    );
                }
            } else if !valid_existing {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "the recorded workspace path exists but is not the exact expected worktree",
                    serde_json::json!({"stage":"retry_existing_worktree_reinspection","observed":observed}),
                );
            }
            if !workspace_path_matches_tuple(&tuple) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    "the worktree created by the explicit retry did not match the immutable repository identity and base revision",
                    serde_json::json!({"stage":"retry_postcreate_reinspection","observed":inspect_workspace_tuple(&tuple)}),
                );
            }
            if let Err(error) = crate::workspace::require_no_gitlinks(
                &tuple.workspace_path,
                &[&tuple.base_revision],
            ) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!(
                        "explicit worktree retry cannot safely prepare this repository: {error:#}"
                    ),
                    serde_json::json!({"stage":"retry_gitlink_inspection","error":format!("{error:#}")}),
                );
            }
            if let Err(error) = crate::workspace::branch::stage(&self.store, attempt_id, fresh) {
                return retain_workspace_recovery(
                    &self.store,
                    operation_id,
                    &request_hash,
                    &tuple,
                    &format!("Cannot confirm workspace ownership. Keep this copy and check recovery. {error:#}"),
                    serde_json::json!({"stage":"retry_workspace_ownership"}),
                );
            }
            if !single_agent {
                if let Err(error) = crate::trip::materialize_project_policy(
                    &self.store,
                    &tuple.attempt_id,
                    &tuple.workspace_path,
                ) {
                    return retain_workspace_recovery(
                        &self.store,
                        operation_id,
                        &request_hash,
                        &tuple,
                        &format!(
                            "explicit worktree retry policy materialization requires recovery: {error:#}"
                        ),
                        serde_json::json!({"stage":"retry_policy_materialization","error":format!("{error:#}"),"after":inspect_workspace_tuple(&tuple)}),
                    );
                }
            }
        }
        if let Err(error) = crate::workspace::setup::prepare(&self.store, attempt_id) {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &error.to_string(),
                serde_json::json!({"stage":"retry_workspace_setup"}),
            );
        }
        before_promotion();
        let detail = if main {
            serde_json::json!({"attempt_id":attempt_id,"workspace_path":tuple.workspace_path,
                "borrowed_checkout_unchanged":true,"fresh_provider_call":false})
        } else {
            serde_json::json!({"attempt_id":attempt_id,"task_id":task_id,
                "workspace_path":tuple.workspace_path.to_string_lossy(),
                "worktree_deleted":false,"fresh_provider_call":false})
        };
        let mut mode = successor::Mode::Retry {
            operation: operation_id,
            tuple: &tuple,
            guards: Some((preparation_guard, repository_guard)),
        };
        match publish_workspace_recovery(
            &self.store,
            operation_id,
            &request_hash,
            &tuple,
            detail,
            &mut mode,
        ) {
            Ok(result) => Ok(result),
            Err(error) => retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                &format!("Workspace preparation changed before recovery publication: {error:#}"),
                serde_json::json!({"stage":"retry_promotion","error":format!("{error:#}")}),
            ),
        }
    }

    pub(crate) fn cancel_workspace_reservation(
        &self,
        operation_id: &str,
        task_id: &str,
        attempt_id: &str,
        workspace_id: &str,
        expected_version: i64,
    ) -> Result<OperationResult> {
        let _preparation = self.store.try_root_preparation_guard()?;
        let request = serde_json::json!({
            "operation":"cancel_workspace_reservation","task_id":task_id,
            "attempt_id":attempt_id,"workspace_id":workspace_id,
            "expected_version":expected_version,
        });
        let request_hash = crate::store::json_hash(&request)?;
        let Some(tuple) = reserve_workspace_recovery_operation(
            &self.store,
            operation_id,
            "cancel_workspace_reservation",
            &request_hash,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?
        else {
            return self
                .store
                .operation_receipt(
                    operation_id,
                    "human_control",
                    "workspace_recovery",
                    &request_hash,
                )?
                .map(serde_json::from_value)
                .transpose()?
                .ok_or_else(|| anyhow!("workspace recovery receipt disappeared"));
        };
        let observation = inspect_workspace_tuple(&tuple);
        let active_ownership = {
            let connection = self.store.lock()?;
            connection.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
                     WHERE rg.attempt_id=?1 AND s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
                    UNION ALL
                    SELECT 1 FROM check_runs WHERE attempt_id=?1
                     AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
                 )",
                params![attempt_id],
                |row| row.get::<_, bool>(0),
            )?
        };
        if active_ownership {
            return retain_workspace_recovery(
                &self.store,
                operation_id,
                &request_hash,
                &tuple,
                "workspace cancellation is blocked while exact provider or check ownership remains active or uncertain",
                serde_json::json!({"stage":"cancel_ownership_inventory","workspace":observation}),
            );
        }
        let now = Utc::now().to_rfc3339();
        let mut connection = self.store.lock()?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = workspace_recovery_tuple_in(
            &transaction,
            task_id,
            attempt_id,
            workspace_id,
            expected_version,
        )?;
        if current.is_none() {
            let result = OperationResult {
                operation_id: operation_id.to_owned(),
                entity_kind: "workspace".to_owned(),
                entity_id: workspace_id.to_owned(),
                version: Some(expected_version),
                state: "workspace_recovery_stale".to_owned(),
                detail: serde_json::json!({
                    "task_id":task_id,
                    "attempt_id":attempt_id,
                    "workspace_path":tuple.workspace_path.to_string_lossy(),
                    "reason":"workspace recovery was reconciled or superseded before cancellation could commit",
                    "worktree_deleted":false,
                }),
            };
            finalize_workspace_recovery_operation_in(
                &transaction,
                operation_id,
                &request_hash,
                &result,
                &now,
            )?;
            transaction.commit()?;
            return Ok(result);
        }
        transaction.execute(
            "UPDATE workspaces SET state='abandoned',updated_at=?1 WHERE id=?2 AND attempt_id=?3",
            params![now, workspace_id, attempt_id],
        )?;
        transaction.execute(
            "UPDATE claims SET state='cancelled',updated_at=?1 WHERE id=?2 AND state='unknown'",
            params![now, tuple.claim_id],
        )?;
        transaction.execute(
            "UPDATE attempts SET status='cancelled',updated_at=?1 WHERE id=?2 AND status='needs_recovery'",
            params![now, attempt_id],
        )?;
        transaction.execute(
            "UPDATE tasks SET lifecycle='cancelled',attention='none',version=version+1,updated_at=?1
             WHERE id=?2 AND version=?3",
            params![now, task_id, expected_version],
        )?;
        transaction.execute(
            "UPDATE recovery_records SET state='resolved_workspace_cancelled',resolved_at=?1,updated_at=?1,
                    detail_json=json_set(detail_json,'$.cancellation_observation',json(?2),'$.worktree_deleted',false)
             WHERE attempt_id=?3 AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='workspace_reservation'
               AND json_extract(detail_json,'$.workspace_id')=?4",
            params![now, observation.to_string(), attempt_id, workspace_id],
        )?;
        let result = OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: workspace_id.to_owned(),
            version: Some(expected_version + 1),
            state: "workspace_reservation_cancelled".to_owned(),
            detail: serde_json::json!({
                "task_id":task_id,"attempt_id":attempt_id,"workspace_path":tuple.workspace_path.to_string_lossy(),
                "worktree_deleted":false,"surviving_path_requires_explicit_cleanup":tuple.workspace_path.exists(),
            }),
        };
        finalize_workspace_recovery_operation_in(
            &transaction,
            operation_id,
            &request_hash,
            &result,
            &now,
        )?;
        transaction.commit()?;
        Ok(result)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkspaceRecoveryTuple {
    task_id: String,
    task_version: i64,
    attempt_id: String,
    workspace_id: String,
    claim_id: String,
    repository_identity: String,
    repository_path: PathBuf,
    base_revision: String,
    workspace_path: PathBuf,
}

fn workspace_recovery_tuple_in(
    transaction: &Connection,
    task_id: &str,
    attempt_id: &str,
    workspace_id: &str,
    expected_version: i64,
) -> Result<Option<WorkspaceRecoveryTuple>> {
    transaction
        .query_row(
            "SELECT a.task_id,a.id,w.id,c.id,w.repository_identity,p.repository_path,w.base_revision,w.path
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN workspaces w ON w.attempt_id=a.id JOIN claims c ON c.attempt_id=a.id
             WHERE t.id=?1 AND t.version=?2 AND a.id=?3 AND a.status='needs_recovery'
               AND t.lifecycle NOT IN ('done','cancelled') AND t.archived_at IS NULL
               AND w.id=?4 AND w.state IN ('unknown','recovery_required') AND c.state='unknown'
               AND NOT EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=a.id)
               AND c.task_id=t.id AND c.repository_identity=w.repository_identity
               AND EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=a.id
                   AND r.state='attention_required'
                   AND json_extract(r.detail_json,'$.kind')='workspace_reservation'
                   AND json_extract(r.detail_json,'$.workspace_id')=w.id)",
            params![task_id, expected_version, attempt_id, workspace_id],
            |row| {
                Ok(WorkspaceRecoveryTuple {
                    task_id: row.get(0)?,
                    task_version: expected_version,
                    attempt_id: row.get(1)?,
                    workspace_id: row.get(2)?,
                    claim_id: row.get(3)?,
                    repository_identity: row.get(4)?,
                    repository_path: row.get::<_, String>(5)?.into(),
                    base_revision: row.get(6)?,
                    workspace_path: row.get::<_, String>(7)?.into(),
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn reserve_workspace_recovery_operation(
    store: &Store,
    operation_id: &str,
    operation: &str,
    request_hash: &str,
    task_id: &str,
    attempt_id: &str,
    workspace_id: &str,
    expected_version: i64,
) -> Result<Option<WorkspaceRecoveryTuple>> {
    if operation_id.trim().is_empty() {
        bail!("operation_id is required")
    }
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String)> = transaction
        .query_row(
            "SELECT request_hash,result_json FROM operation_receipts WHERE operation_id=?1
             AND actor_key='human_control' AND operation_kind='workspace_recovery'",
            params![operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((stored_hash, _)) = existing {
        if stored_hash != request_hash {
            bail!("operation ID was already used with different input")
        }
        transaction.commit()?;
        return Ok(None);
    }
    if operation == "retry_workspace_reservation" {
        crate::delivery::require_local_write(&transaction, attempt_id)?;
    }
    let tuple = workspace_recovery_tuple_in(
        &transaction,
        task_id,
        attempt_id,
        workspace_id,
        expected_version,
    )?
    .ok_or_else(|| {
        anyhow!("workspace recovery tuple is stale, terminal, or lacks its exact recovery record")
    })?;
    let now = Utc::now().to_rfc3339();
    let pending = OperationResult {
        operation_id: operation_id.to_owned(),
        entity_kind: "workspace".to_owned(),
        entity_id: workspace_id.to_owned(),
        version: Some(expected_version),
        state: "workspace_recovery_reserved".to_owned(),
        detail: serde_json::json!({"operation":operation,"attempt_id":attempt_id}),
    };
    transaction.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(?1,'human_control','workspace_recovery',?2,?3,?4)",
        params![operation_id, request_hash, serde_json::to_string(&pending)?, now],
    )?;
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','workspace.recovery.reserved','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            workspace_id,
            serde_json::json!({"operation":operation,"attempt_id":attempt_id,"task_id":task_id}).to_string(),
            now
        ],
    )?;
    transaction.commit()?;
    Ok(Some(tuple))
}

fn publish_workspace_recovery<'a>(
    store: &'a Store,
    operation_id: &str,
    request_hash: &str,
    tuple: &WorkspaceRecoveryTuple,
    detail: serde_json::Value,
    mode: &mut successor::Mode<'a>,
) -> Result<OperationResult> {
    let prepared =
        prepare_workspace_promotion(store, &tuple.workspace_id, &tuple.attempt_id, mode)?;
    let now = Utc::now().to_rfc3339();
    let mut connection = store.admission_connection()?;
    let transaction =
        connection.transaction_with_behavior(successor::publication(prepared.replay.as_ref()))?;
    if workspace_recovery_tuple_in(
        &transaction,
        &tuple.task_id,
        &tuple.attempt_id,
        &tuple.workspace_id,
        tuple.task_version,
    )?
    .as_ref()
        != Some(tuple)
        || !latest_recovery(&transaction, &tuple.workspace_id, operation_id)?
    {
        bail!("workspace recovery tuple is stale or terminal")
    }
    if !promote_workspace_reservation_in(
        &transaction,
        &tuple.workspace_id,
        &tuple.attempt_id,
        prepared,
        &now,
    )? {
        bail!("workspace reservation did not promote")
    }
    let version = transaction.query_row(
        "SELECT version FROM tasks WHERE id=?1",
        params![tuple.task_id],
        |row| row.get(0),
    )?;
    let result = OperationResult {
        operation_id: operation_id.into(),
        entity_kind: "workspace".into(),
        entity_id: tuple.workspace_id.clone(),
        version: Some(version),
        state: "workspace_reservation_recovered".into(),
        detail,
    };
    finalize_workspace_recovery_operation_in(
        &transaction,
        operation_id,
        request_hash,
        &result,
        &now,
    )?;
    transaction.commit()?;
    Ok(result)
}

fn finalize_workspace_recovery_operation_in(
    transaction: &rusqlite::Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    result: &OperationResult,
    now: &str,
) -> Result<()> {
    let changed = transaction.execute(
        "UPDATE operation_receipts SET result_json=?1 WHERE operation_id=?2
         AND actor_key='human_control' AND operation_kind='workspace_recovery' AND request_hash=?3
         AND json_extract(result_json,'$.state')='workspace_recovery_reserved'",
        params![serde_json::to_string(result)?, operation_id, request_hash],
    )?;
    if changed != 1 {
        bail!("workspace recovery receipt is missing or changed")
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','workspace.recovery.finalized','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            operation_id,
            &result.entity_id,
            serde_json::to_string(result)?,
            now
        ],
    )?;
    Ok(())
}

// A GitHub read releases preparation ownership. A newer recovery can then
// supersede the reader even if the workspace tuple has not changed.
fn latest_recovery(db: &Connection, workspace: &str, operation: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT operation_id=?1 FROM audit_events
         WHERE entity_kind='workspace' AND entity_id=?2 AND event_code='workspace.recovery.reserved'
         ORDER BY rowid DESC LIMIT 1",
        params![operation, workspace],
        |r| r.get(0),
    )?)
}

fn retain_workspace_recovery(
    store: &Store,
    operation_id: &str,
    request_hash: &str,
    tuple: &WorkspaceRecoveryTuple,
    reason: &str,
    observation: serde_json::Value,
) -> Result<OperationResult> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = workspace_recovery_tuple_in(
        &transaction,
        &tuple.task_id,
        &tuple.attempt_id,
        &tuple.workspace_id,
        tuple.task_version,
    )?;
    // Filesystem work can outlive cancellation or another recovery. Only the
    // original recovery tuple may be held again; a late failure owns its receipt.
    let result = if current.as_ref() == Some(tuple)
        && latest_recovery(&transaction, &tuple.workspace_id, operation_id)?
    {
        record_workspace_reservation_recovery_in(
            &transaction,
            &tuple.attempt_id,
            Some(&tuple.task_id),
            &tuple.workspace_id,
            reason,
            observation,
        )?;
        OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: tuple.workspace_id.clone(),
            version: None,
            state: "workspace_recovery_required".to_owned(),
            detail: serde_json::json!({
                "task_id":tuple.task_id,"attempt_id":tuple.attempt_id,"reason":reason,
                "worktree_deleted":false,
            }),
        }
    } else {
        OperationResult {
            operation_id: operation_id.to_owned(),
            entity_kind: "workspace".to_owned(),
            entity_id: tuple.workspace_id.clone(),
            version: None,
            state: "workspace_recovery_stale".to_owned(),
            detail: serde_json::json!({
                "task_id":tuple.task_id,"attempt_id":tuple.attempt_id,
                "reason":"Workspace recovery was reconciled or superseded before this operation could record its failure.",
                "worktree_deleted":false,
            }),
        }
    };
    finalize_workspace_recovery_operation_in(
        &transaction,
        operation_id,
        request_hash,
        &result,
        &Utc::now().to_rfc3339(),
    )?;
    transaction.commit()?;
    Ok(result)
}

fn inspect_workspace_tuple(tuple: &WorkspaceRecoveryTuple) -> serde_json::Value {
    if !tuple.workspace_path.exists() {
        return serde_json::json!({"path_exists":false,"path":tuple.workspace_path});
    }
    crate::workspace::inspect_for_registration(&tuple.workspace_path)
        .map(|repository| {
            serde_json::json!({
                "path_exists":true,"path":tuple.workspace_path,
                "repository_identity":repository.identity,"head":repository.head,
            })
        })
        .unwrap_or_else(|error| {
            serde_json::json!({
                "path_exists":true,"path":tuple.workspace_path,
                "inspection_error":format!("{error:#}"),
            })
        })
}

fn workspace_path_matches_tuple(tuple: &WorkspaceRecoveryTuple) -> bool {
    let observed = inspect_workspace_tuple(tuple);
    observed
        .get("repository_identity")
        .and_then(serde_json::Value::as_str)
        == Some(tuple.repository_identity.as_str())
        && observed.get("head").and_then(serde_json::Value::as_str)
            == Some(tuple.base_revision.as_str())
}

pub(crate) fn record_workspace_reservation_recovery(
    store: &Store,
    attempt_id: &str,
    workspace_id: &str,
    reason: &str,
    observation: serde_json::Value,
) -> Result<()> {
    let mut connection = store.lock()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    record_workspace_reservation_recovery_in(
        &transaction,
        attempt_id,
        None,
        workspace_id,
        reason,
        observation,
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) fn record_workspace_reservation_recovery_in(
    transaction: &Transaction<'_>,
    attempt_id: &str,
    expected_task_id: Option<&str>,
    workspace_id: &str,
    reason: &str,
    observation: serde_json::Value,
) -> Result<()> {
    // A late producer must not reopen an already committed cancellation.
    let cancelled: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
         JOIN claims c ON c.attempt_id=a.id WHERE a.id=?1 AND w.id=?2
           AND (?3 IS NULL OR a.task_id=?3) AND a.status='cancelled'
           AND w.state='abandoned' AND c.state='cancelled')",
        params![attempt_id, workspace_id, expected_task_id],
        |row| row.get(0),
    )?;
    if cancelled {
        return Ok(());
    }
    let now = Utc::now().to_rfc3339();
    let (task_id, claim_id, identity, path, base, repository_path): (
        String,
        String,
        String,
        String,
        String,
        String,
    ) = transaction.query_row(
        "SELECT a.task_id,c.id,w.repository_identity,w.path,w.base_revision,p.repository_path
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN claims c ON c.attempt_id=a.id JOIN workspaces w ON w.attempt_id=a.id
             JOIN projects p ON p.id=t.project_id
             WHERE a.id=?1 AND w.id=?2 AND (?3 IS NULL OR a.task_id=?3)",
        params![attempt_id, workspace_id, expected_task_id],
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
    transaction.execute(
        "UPDATE workspaces SET state='recovery_required',updated_at=?1
         WHERE id=?2 AND attempt_id=?3",
        params![now, workspace_id, attempt_id],
    )?;
    transaction.execute(
        "UPDATE claims SET state='unknown',updated_at=?1 WHERE id=?2 AND attempt_id=?3",
        params![now, claim_id, attempt_id],
    )?;
    transaction.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2",
        params![now, attempt_id],
    )?;
    // Generic Cancel shares pause_requested with Pause. Only a failed Cancel
    // that produced this task revision can yield to recovery.
    transaction.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+CASE WHEN attention='needs_recovery' THEN 0 ELSE 1 END,updated_at=?1 WHERE id=?2
           AND attention NOT IN ('paused','restart_parked','resume_failed')
           AND (attention <> 'pause_requested' OR (
               EXISTS(SELECT 1 FROM controls WHERE attempt_id=?3 AND kind='cancel'
                   AND state='recovery_required' AND expected_version=tasks.version-1)
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?3 AND kind='pause_now'
                   AND state NOT IN ('rejected','finished','cancelled','superseded'))
           ))
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?2)",
        params![now, task_id, attempt_id],
    )?;
    let detail = serde_json::json!({
        "kind":"workspace_reservation",
        "workspace_id":workspace_id,
        "claim_id":claim_id,
        "attempt_id":attempt_id,
        "task_id":task_id,
        "repository_identity":identity,
        "repository_path":repository_path,
        "worktree_path":path,
        "base_revision":base,
        "reason":reason,
        "observed_filesystem":observation,
        "observed_at":now,
    });
    let existing: Option<String> = transaction
        .query_row(
            "SELECT id FROM recovery_records WHERE attempt_id=?1 AND state='attention_required'
               AND json_extract(detail_json,'$.kind')='workspace_reservation'
               AND json_extract(detail_json,'$.workspace_id')=?2 ORDER BY created_at DESC LIMIT 1",
            params![attempt_id, workspace_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        transaction.execute(
            "UPDATE recovery_records SET detail_json=?1,updated_at=?2 WHERE id=?3",
            params![detail.to_string(), now, id],
        )?;
    } else {
        transaction.execute(
            "INSERT INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
             VALUES(?1,?2,'attention_required',?3,?4,?4)",
            params![
                uuid::Uuid::new_v4().to_string(),
                attempt_id,
                detail.to_string(),
                now
            ],
        )?;
    }
    transaction.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','workspace.reservation.recovery_required','workspace',?3,?4,?5)",
        params![
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
            workspace_id,
            detail.to_string(),
            now
        ],
    )?;
    Ok(())
}

// Only known, static workspace failures can identify a more specific pre-creation stage.
fn reservation_hold(error: &anyhow::Error) -> (&'static str, &'static str) {
    if error.is::<crate::workspace::branch::TaskBranchOccupied>() {
        return (
            "repository_inspection",
            "The task branch is already in use. Keep the existing work and review the task branch.",
        );
    }
    match error.downcast_ref::<&'static str>().copied() {
        Some("Selected edits changed or are unavailable. Preview workspace setup again."
            | "Selected edits changed. Review workspace setup again."
            | "Check out the exact starting branch and commit to include unfinished edits."
            | "The reviewed input changed. Review the workspace again.") => (
            "repository_inspection",
            "The selected edits or checkout changed. Keep your files and review a new workspace selection before starting again.",
        ),
        Some("The project folder changed. Validate and relink it in Project settings.") => (
            "repository_identity",
            "The project registration changed after reservation. Verify the project folder in Project settings before retrying.",
        ),
        Some("Resolve the pending publication or merge before changing this workspace.") => (
            "repository_inspection",
            "Resolve the pending publication or merge before retrying workspace preparation.",
        ),
        Some("The starting branch changed before the workspace could be prepared."
            | "Choose an existing, unambiguous local starting branch in Workspace setup.") => (
            "repository_base_revision",
            "Check the selected starting branch and its reserved commit before retrying.",
        ),
        Some("The task's reserved commit or workspace identity changed.") => (
            "repository_inspection",
            "Check the reserved commit and workspace identity before retrying.",
        ),
        _ => (
            "repository_inspection",
            "Review the workspace reservation and project settings before retrying.",
        ),
    }
}

fn local_workspace_recovery_error(error: anyhow::Error) -> Result<anyhow::Error> {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(|error| {
                !matches!(error, rusqlite::Error::QueryReturnedNoRows)
                    && error.sqlite_error_code() != Some(rusqlite::ErrorCode::ConstraintViolation)
            })
    }) {
        return Err(
            error.context("Workspace startup reconciliation could not use the state database")
        );
    }
    Ok(error)
}

fn fence_workspace_without_claim(store: &Store, attempt: &str, workspace: &str) -> Result<bool> {
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let task: Option<String> = tx
        .query_row(
            "SELECT a.task_id FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
             JOIN tasks t ON t.id=a.task_id
             WHERE a.id=?1 AND w.id=?2 AND a.status NOT IN ('cancelled','done','failed')
               AND t.lifecycle NOT IN ('done','cancelled')
               AND NOT EXISTS(SELECT 1 FROM claims WHERE attempt_id=a.id)",
            params![attempt, workspace],
            |row| row.get(0),
        )
        .optional()?;
    let Some(task) = task else {
        return Ok(false);
    };
    let now = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE workspaces SET state='recovery_required',updated_at=?1
         WHERE id=?2 AND state!='recovery_required'",
        params![now, workspace],
    )?;
    tx.execute(
        "UPDATE attempts SET status='needs_recovery',updated_at=?1
         WHERE id=?2 AND status!='needs_recovery'",
        params![now, attempt],
    )?;
    tx.execute(
        "UPDATE tasks SET attention='needs_recovery',version=version+1,updated_at=?1
         WHERE id=?2 AND attention!='needs_recovery'",
        params![now, task],
    )?;
    let recorded = tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         SELECT ?1,?1,'service','workspace.reservation.missing_claim','workspace',?2,
                json_object('attempt_id',?3,'task_id',?4,'reason','Workspace reservation has no required claim'),?5
         WHERE NOT EXISTS(SELECT 1 FROM audit_events
           WHERE event_code='workspace.reservation.missing_claim' AND entity_kind='workspace' AND entity_id=?2)",
        params![uuid::Uuid::new_v4().to_string(), workspace, attempt, task, now],
    )?;
    tx.commit()?;
    if recorded == 1 {
        tracing::error!(
            workspace_id = %workspace,
            attempt_id = %attempt,
            task_id = %task,
            "Workspace reservation fenced because its claim is missing"
        );
    }
    Ok(true)
}

fn validate_borrowed_reservation(store: &Store, attempt: &str, policy_json: &str) -> Result<()> {
    let policy: serde_json::Value = serde_json::from_str(policy_json)?;
    let (task, path, repository, base, baseline): (String, String, String, String, String) = {
        let connection = store.lock()?;
        connection.query_row("SELECT a.task_id,w.path,p.repository_path,w.base_revision,b.manifest_json FROM workspaces w
            JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
            JOIN claims c ON c.attempt_id=a.id AND c.repository_identity=w.repository_identity AND c.state IN ('reserved','unknown','running')
            JOIN snapshots b ON b.id=json_extract(w.policy_json,'$.baseline_snapshot_id') AND b.attempt_id=a.id AND b.workspace_id=w.id
              AND b.kind='baseline' AND b.complete=1 WHERE a.id=?1 AND w.policy_json=?2",params![attempt,policy_json], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?
    };
    let reader = store.independent_reader()?;
    let connection = reader.lock()?;
    crate::workflow::validate_workspace_checkout(&connection, &task, &policy)?;
    let active: bool =
        connection.query_row(crate::review::ACTIVE_WRITER_SQL, params![attempt], |row| {
            row.get(0)
        })?;
    drop(connection);
    if active {
        bail!("Exact writer quiescence is required before recovering Main preparation")
    }
    let repository = crate::workspace::inspect(Path::new(&repository))?;
    crate::workspace::prepare(&repository, Path::new(&path), &base, &policy)?;
    if !crate::snapshot::verify_materialized(&serde_json::from_str(&baseline)?, Path::new(&path))? {
        bail!("Starting checkout bytes changed or the baseline is unavailable; restore the reviewed starting state or cancel and authorize a new task")
    }
    Ok(())
}

fn require_workspace_recovery_without_cancellation(
    connection: &Connection,
    attempt_id: &str,
) -> Result<()> {
    let cancellation_pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM controls WHERE attempt_id=?1 AND kind='cancel'
           AND state IN ('requested','draining','recovery_required'))",
        params![attempt_id],
        |row| row.get(0),
    )?;
    if cancellation_pending {
        bail!("Cancellation is still pending. Choose Verify and cancel reservation to finish cancelling this task.")
    }
    Ok(())
}

fn validate_workspace_recovery_policy(
    connection: &Connection,
    attempt_id: &str,
    policy_json: &str,
) -> Result<()> {
    require_workspace_recovery_without_cancellation(connection, attempt_id)?;
    match crate::workflow::attempt_family(connection, attempt_id)? {
        crate::domain::WorkflowFamily::Trip => {
            crate::trip::validate_materialized_policy(policy_json)?;
            Ok(())
        }
        crate::domain::WorkflowFamily::SingleAgent => {
            let task_id: String = connection.query_row(
                "SELECT task_id FROM attempts WHERE id=?1",
                params![attempt_id],
                |row| row.get(0),
            )?;
            crate::workflow::validate_workspace_checkout(
                connection,
                &task_id,
                &serde_json::from_str(policy_json)?,
            )?;
            crate::workflow::require_single_agent_workspace_recovery_state(connection, attempt_id)?;
            Ok(())
        }
    }
}

#[derive(PartialEq, Eq)]
struct WorkspacePromotionIdentity {
    path: PathBuf,
    repository_path: PathBuf,
    identity: String,
    base: String,
}

fn single_agent_promotion_identity(
    connection: &Connection,
    attempt_id: &str,
    workspace_id: &str,
) -> Result<Option<WorkspacePromotionIdentity>> {
    if crate::workflow::attempt_family(connection, attempt_id)?
        != crate::domain::WorkflowFamily::SingleAgent
    {
        return Ok(None);
    }
    Ok(Some(connection.query_row(
        "SELECT w.path,p.repository_path,w.repository_identity,w.base_revision
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         JOIN workspaces w ON w.attempt_id=a.id WHERE a.id=?1 AND w.id=?2",
        params![attempt_id, workspace_id],
        |row| {
            Ok(WorkspacePromotionIdentity {
                path: row.get::<_, String>(0)?.into(),
                repository_path: row.get::<_, String>(1)?.into(),
                identity: row.get(2)?,
                base: row.get(3)?,
            })
        },
    )?))
}

struct PreparedWorkspacePromotion {
    replay: Option<successor::Verified>,
    setup_binding: Option<String>,
    policy_json: String,
    main: bool,
    single_agent_identity: Option<WorkspacePromotionIdentity>,
    lessons: Option<crate::ledger::PreparedLessons>,
}

const LOST_WORKSPACE: &str = "The registered task copy is missing. Restore the original task copy and its Git registration before retrying.";

fn lost_owned_workspace(db: &Connection, attempt: &str) -> Result<bool> {
    // Fresh planning links the parent before creating the child's first worktree.
    let fresh = crate::workspace::branch::fresh_parent(db, attempt)?;
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspaces w JOIN delivery_workspaces d ON d.workspace_id=w.id
          WHERE w.attempt_id=?1) OR EXISTS(SELECT 1 FROM task_branch_owners
          WHERE attempt_id=?1 AND (state!='reserved' OR parent IS NOT ?2))",
        params![attempt, fresh],
        |r| r.get(0),
    )?)
}

fn prepare_workspace_promotion<'a>(
    store: &'a Store,
    workspace_id: &str,
    attempt_id: &str,
    mode: &mut successor::Mode<'a>,
) -> Result<PreparedWorkspacePromotion> {
    let (policy_json, single_agent_identity) = {
        let reader = store.independent_reader()?;
        let connection = reader.lock()?;
        crate::workspace::branch::verify(&connection, attempt_id)?;
        crate::workspace::branch::verify_fresh_recovery(&connection, attempt_id)?;
        if let Some((task, base)) =
            crate::workspace::reservation::pin_binding(&connection, attempt_id)?
        {
            if connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_dependencies WHERE task_id=?1)",
                [&task],
                |r| r.get::<_, bool>(0),
            )? {
                let (repo, _) = crate::workspace::reservation::project(&connection, &task)?;
                Scheduler::validate_dependencies(&connection, &task, &repo, &base, false)?;
            }
        }
        let policy_json: String = connection.query_row(
            "SELECT policy_json FROM workspaces WHERE id=?1 AND attempt_id=?2",
            params![workspace_id, attempt_id],
            |row| row.get(0),
        )?;
        let identity = single_agent_promotion_identity(&connection, attempt_id, workspace_id)?;
        if identity.is_some() {
            crate::workflow::require_single_agent_workspace_recovery(&connection, attempt_id)?;
        }
        (policy_json, identity)
    };
    let main = crate::workspace::policy_mode(&serde_json::from_str(&policy_json)?)?
        == crate::domain::WorkspaceMode::MainCheckout;
    if main {
        validate_borrowed_reservation(store, attempt_id, &policy_json)?;
    }
    if let Some(binding) = &single_agent_identity {
        let repository = crate::workspace::inspect_for_registration(&binding.repository_path)?;
        let workspace = crate::workspace::inspect_for_registration(&binding.path)?;
        if repository.identity != binding.identity
            || (main && repository.head != binding.base)
            || workspace.identity != binding.identity
            || workspace.head != binding.base
            || workspace.root != binding.path.canonicalize()?
            || (!main && workspace.root == repository.root)
        {
            bail!("Single agent recovery requires its exact repository, starting revision and separate isolated worktree")
        }
    }
    Ok(PreparedWorkspacePromotion {
        setup_binding: crate::workspace::setup::ready_binding(store, attempt_id)?,
        policy_json,
        main,
        single_agent_identity,
        lessons: crate::ledger::prepare_lessons(
            store,
            attempt_id,
            crate::ledger::lesson_deadline(),
        ),
        replay: successor::prepare(store, attempt_id, mode)?,
    })
}

pub(crate) fn promote_workspace_reservation(
    store: &Store,
    workspace_id: &str,
    attempt_id: &str,
) -> Result<bool> {
    let prepared = prepare_workspace_promotion(
        store,
        workspace_id,
        attempt_id,
        &mut successor::Mode::Inspect,
    )?;
    let mut connection = store.admission_connection()?;
    let transaction =
        connection.transaction_with_behavior(successor::publication(prepared.replay.as_ref()))?;
    let promoted = promote_workspace_reservation_in(
        &transaction,
        workspace_id,
        attempt_id,
        prepared,
        &Utc::now().to_rfc3339(),
    )?;
    transaction.commit()?;
    Ok(promoted)
}

fn promote_workspace_reservation_in(
    transaction: &rusqlite::Transaction<'_>,
    workspace_id: &str,
    attempt_id: &str,
    prepared: PreparedWorkspacePromotion,
    now: &str,
) -> Result<bool> {
    let workspace_started = std::time::Instant::now();
    if crate::workspace::reservation::setup_binding(transaction, attempt_id)?
        != prepared.setup_binding
    {
        bail!("Workspace setup changed during recovery.");
    }
    if prepared.replay.is_none() {
        crate::workspace::branch::verify(transaction, attempt_id)?;
    }
    let (task_id, lifecycle, policy_json, workspace_state, attempt_status): (
        String,
        String,
        String,
        String,
        String,
    ) = transaction
        .query_row(
            "SELECT a.task_id,t.lifecycle,w.policy_json,w.state,a.status FROM attempts a
             JOIN tasks t ON t.id=a.task_id JOIN workspaces w ON w.attempt_id=a.id
             WHERE a.id=?1 AND w.id=?2
               AND ((a.status IN ('needs_recovery','workspace_reserved')
                       AND w.state IN ('reserved','unknown','recovery_required'))
                    OR (a.status='workspace_reserved' AND w.state='ready'))
               AND t.lifecycle NOT IN ('done','cancelled')",
            params![attempt_id, workspace_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| anyhow!("workspace recovery tuple is stale or terminal"))?;
    if policy_json != prepared.policy_json
        || single_agent_promotion_identity(transaction, attempt_id, workspace_id)?
            != prepared.single_agent_identity
    {
        bail!("workspace policy or identity changed before recovery publication")
    }
    validate_workspace_recovery_policy(transaction, attempt_id, &policy_json)?;
    if prepared.main {
        crate::workflow::validate_workspace_checkout(
            transaction,
            &task_id,
            &serde_json::from_str(&policy_json)?,
        )?;
    }
    let held = prepared.replay.is_some()
        || serde_json::from_str::<serde_json::Value>(&policy_json)
            .ok()
            .and_then(|value| value.get("validation").and_then(serde_json::Value::as_bool))
            == Some(true)
        || lifecycle == "validation"
        || !crate::workflow::workspace_automatic_dispatch_allowed(transaction, attempt_id)?
        || !task_access::dispatch_allowed_in(transaction, attempt_id)?
        || start::workspace_held(transaction, attempt_id, workspace_id)?;
    successor::publish(transaction, attempt_id, workspace_id, prepared.replay)?;
    let workspace_changed = transaction.execute(
        "UPDATE workspaces SET state='ready',updated_at=?1 WHERE id=?2 AND attempt_id=?3
           AND (state IN ('reserved','unknown','recovery_required')
                OR (state='ready' AND ?4='ready' AND ?5='workspace_reserved'))",
        params![
            now,
            workspace_id,
            attempt_id,
            workspace_state,
            attempt_status
        ],
    )?;
    if workspace_changed != 1 {
        return Ok(false);
    }
    let claim_changed = transaction.execute(
        "UPDATE claims SET state='running',updated_at=?1 WHERE attempt_id=?2
           AND (state IN ('unknown','reserved')
                OR (state='running' AND ?3='ready' AND ?4='workspace_reserved'))",
        params![now, attempt_id, workspace_state, attempt_status],
    )?;
    let attempt_changed = transaction.execute(
        "UPDATE attempts SET status=?1,updated_at=?2 WHERE id=?3 AND status IN ('needs_recovery','workspace_reserved')",
        params![if held { "held" } else { "running" }, now, attempt_id],
    )?;
    let task_changed = transaction.execute(
        "UPDATE tasks SET attention=?1,version=version+CASE WHEN attention=?1 THEN 0 ELSE 1 END,updated_at=?2 WHERE id=?3",
        params![if held { "paused" } else { "none" }, now, task_id],
    )?;
    if claim_changed != 1 || attempt_changed != 1 || task_changed != 1 {
        bail!("workspace recovery tuple changed before atomic promotion")
    }
    transaction.execute(
        "UPDATE recovery_records SET state='resolved_workspace_verified',resolved_at=?1,updated_at=?1
         WHERE attempt_id=?2 AND state='attention_required'
           AND json_extract(detail_json,'$.kind')='workspace_reservation'
           AND json_extract(detail_json,'$.workspace_id')=?3",
        params![now, attempt_id, workspace_id],
    )?;
    let workspace_elapsed = workspace_started.elapsed();
    crate::ledger::publish_workspace_lessons(
        transaction,
        attempt_id,
        prepared.lessons,
        workspace_elapsed,
    )?;
    Ok(true)
}
