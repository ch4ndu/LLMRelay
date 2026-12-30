use super::{
    hold_changed_publication, policy_failure_owned, rework_parent_blocker, Application,
    PendingReworkAdd, ReworkAddStamp,
};
use crate::coordinator::StepEffect;
use crate::store::json_hash;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use sha2::Digest;
use std::path::Path;

pub(crate) enum ReworkSource {
    HumanReceipt,
    Coordinator,
}

pub(crate) enum ReworkPreparation {
    Deferred,
    Materialized,
    Held(serde_json::Value),
}

#[derive(PartialEq, serde::Serialize)]
struct ReworkReservation {
    #[serde(skip)]
    intent_state: String,
    claim: String,
    parent_workspace: String,
    separate_workspace: Option<String>,
    workspace: String,
    base: String,
    head: String,
    manifest_hash: String,
    branch_generation: Option<String>,
}

impl ReworkReservation {
    fn verify_isolated_checkout(&self, path: &Path, identity: &str) -> Result<()> {
        let observed = crate::workspace::inspect_for_registration(path)?;
        if !std::fs::symlink_metadata(path)?.is_dir()
            || observed.identity != identity
            || observed.branch.is_some()
            || observed.head != self.head
            || !crate::workspace::is_ancestor(&observed, &self.base, &observed.head)?
        {
            bail!("The isolated rework checkout no longer matches the reviewed commit.")
        }
        Ok(())
    }
}

impl Application {
    pub(crate) fn rework_control_guard(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.rework_lock
            .lock()
            .map_err(|_| anyhow!("rework mutex is poisoned"))
    }

    // Preparation holds the rework guard from the binding check through commit.
    fn advance_rework_add(&self, attempt: &str, stamp: ReworkAddStamp) -> Result<()> {
        self.pending_rework_adds
            .lock()
            .map_err(|_| anyhow!("Cannot retain rework ownership."))?
            .get_mut(attempt)
            .context("Rework reservation changed.")?
            .stamp = stamp;
        Ok(())
    }

    pub(crate) fn prepare_rework(&self, attempt_id: &str) -> Result<bool> {
        Ok(matches!(
            self.prepare_rework_from(attempt_id, ReworkSource::HumanReceipt)?,
            ReworkPreparation::Materialized
        ))
    }

    pub(crate) fn prepare_rework_from(
        &self,
        attempt_id: &str,
        source: ReworkSource,
    ) -> Result<ReworkPreparation> {
        use crate::workflow::target_admission::{
            linked_publication_retry, requires_publication_proof, rework_authority,
            PUBLICATION_CHANGED,
        };
        use rusqlite::{params, Connection};
        let _rework_guard = self.rework_control_guard()?;
        let (intent, parent, task, identity, snapshot, intent_state, prior_result, original_stamp): (
            String,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
        ) = {
            let connection = self.store.lock()?;
            // A replayed human receipt reaches this boundary without coordinator selection.
            if crate::coordinator::coordinator_hold_open(&connection, attempt_id)? {
                return Ok(ReworkPreparation::Deferred);
            }
            connection.query_row(
                "SELECT ri.id,ri.parent_attempt_id,a.task_id,p.repository_identity,ri.snapshot_id,ri.state,ri.result_json,ri.updated_at
                 FROM rework_intents ri JOIN attempts a ON a.id=ri.new_attempt_id
                 JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
                 WHERE a.id=?1",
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
                    ))
                },
            )?
        };
        {
            let connection = self.store.lock()?;
            let frozen = crate::knowledge::attempt_knowledge_manifest_in(&connection, attempt_id)?;
            if frozen.is_none()
                && crate::knowledge::attempt_knowledge_manifest_in(&connection, &parent)?.is_some()
            {
                bail!("The continuation is missing its frozen knowledge manifest; restore the attempt record before materializing it")
            }
        }
        match intent_state.as_str() {
            "completed" => return Ok(ReworkPreparation::Materialized),
            "cancelled" | "paused" => return Ok(ReworkPreparation::Deferred),
            "recovery_required" => {
                let reason = prior_result
                    .as_deref()
                    .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                    .and_then(|value| value.get("reason")?.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "rework materialization requires recovery".to_owned());
                bail!("rework workspace outcome requires recovery: {reason}")
            }
            "reserved" | "materializing" => {}
            state => bail!("rework intent has unsupported state {state}"),
        }
        let Some(_access) = self.store.cleanup.prepare(&identity)? else {
            return Ok(ReworkPreparation::Deferred);
        };
        let transferred = if intent_state == "materializing" {
            let reader = self.store.independent_reader()?;
            let db = reader.lock()?;
            crate::workspace::branch::transferred(&db, attempt_id)?
        } else {
            false
        };
        if intent_state == "materializing"
            && !transferred
            && matches!(source, ReworkSource::HumanReceipt)
        {
            return Ok(ReworkPreparation::Deferred);
        }
        let workspace_id = uuid::Uuid::new_v4().to_string();
        let published = requires_publication_proof(&*self.store.lock()?, attempt_id)?;
        let (parent_path, parent_policy): (String, String) = self.store.lock()?.query_row(
            "SELECT path,policy_json FROM workspaces WHERE attempt_id=?1",
            params![parent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut child_policy: serde_json::Value = serde_json::from_str(&parent_policy)?;
        let borrowed = crate::workspace::policy_mode(&child_policy)?
            == crate::domain::WorkspaceMode::MainCheckout;
        let destination = if borrowed {
            Path::new(&parent_path).canonicalize()?
        } else {
            self.paths.artifacts.join("worktrees").join(attempt_id)
        };
        if borrowed {
            let reader = self.store.independent_reader()?;
            crate::workflow::validate_workspace_checkout(&*reader.lock()?, &task, &child_policy)?;
            if child_policy["baseline_snapshot_id"].as_str().is_none() {
                bail!("Main rework has no original checkout baseline")
            }
            child_policy
                .as_object_mut()
                .ok_or_else(|| anyhow!("Main workspace policy must be an object"))?
                .remove("main_verification");
            child_policy["lineage_snapshot_id"] = snapshot.clone().into();
            child_policy["rework_start_snapshot_id"] = snapshot.clone().into();
        } else {
            let baseline = child_policy.get("baseline_snapshot_id").cloned();
            child_policy = serde_json::json!({
                "lineage_snapshot_id":snapshot, "no_auto_commit":true, "no_auto_merge":true,
                "workspace_mode":"isolated_worktree", "workspace_ownership":"owned_worktree"
            });
            let reader = self.store.independent_reader()?;
            let db = reader.lock()?;
            if let Some(input) = crate::workspace::reservation::input(&db, &task)? {
                let id = baseline
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .context("Missing selected input baseline.")?;
                crate::workspace::overlay::baseline(&db, &task, &id, &input.commit)?;
                child_policy["baseline_snapshot_id"] = id.into();
            }
        }
        let now = chrono::Utc::now().to_rfc3339();
        // A refused add keeps its exact reservation across coordinator turns.
        let reservation_stamp = if intent_state == "materializing" {
            original_stamp.as_str()
        } else {
            now.as_str()
        };
        let read_reservation = |db: &Connection, state: &str, stamp: &str, published: bool| {
            let (binding, manifest): (ReworkReservation, String) = db.query_row(
                "SELECT b.claim_id,b.parent_workspace_id,b.separate_workspace,b.workspace_id,
                        b.base_revision,b.worktree_head,b.manifest_hash,b.intent_state,s.manifest_json,o.generation
                 FROM rework_workspace_bindings b JOIN workspaces w ON w.id=b.workspace_id
                 JOIN workspaces parent ON parent.id=b.parent_workspace_id
                 JOIN snapshots s ON s.id=b.snapshot_id
                 LEFT JOIN task_branch_owners o ON ?13 AND o.workspace_id=b.workspace_id
                   AND o.attempt_id=b.new_attempt_id
                   AND o.parent=b.parent_attempt_id AND o.task_id=b.task_id AND o.head=b.worktree_head
                   AND o.state=CASE WHEN w.state='ready' THEN 'owned' ELSE 'reserved' END
                 WHERE b.intent_id=?1 AND b.new_attempt_id=?2 AND b.parent_attempt_id=?3
                   AND b.snapshot_id=?4 AND b.task_id=?5 AND b.repository_identity=?6
                   AND b.path=?7 AND parent.path=?8 AND b.reservation=?9 AND w.state=?10
                   AND json_extract(w.policy_json,'$.workspace_mode')=?11 AND parent.policy_json=?12",
                params![intent, attempt_id, parent, snapshot, task, identity, destination.to_string_lossy(),
                    parent_path, stamp, state, if borrowed { "main_checkout" } else { "isolated_worktree" },
                    parent_policy, published],
                |row| Ok((ReworkReservation {
                    claim: row.get(0)?,
                    parent_workspace: row.get(1)?,
                    separate_workspace: row.get(2)?,
                    workspace: row.get(3)?,
                    base: row.get(4)?,
                    head: row.get(5)?,
                    manifest_hash: row.get(6)?,
                    intent_state: row.get(7)?,
                    branch_generation: row.get(9)?,
                }, row.get(8)?)),
            ).context("The rework reservation no longer matches the parent claim and reviewed snapshot.")?;
            if hex::encode(sha2::Sha256::digest(manifest.as_bytes())) != binding.manifest_hash {
                bail!("The reviewed rework manifest changed.")
            }
            Ok((binding, manifest))
        };
        let add_binding = |workspace: &ReworkReservation, published: bool| {
            json_hash(&(
                &intent,
                attempt_id,
                &parent,
                &parent_path,
                &task,
                &identity,
                &destination,
                &snapshot,
                workspace,
                published,
            ))
        };
        let previous = self
            .pending_rework_adds
            .lock()
            .map_err(|_| anyhow!("Cannot confirm rework ownership."))?
            .get(attempt_id)
            .cloned();
        let (reserved_workspace, inserted, published_manifest, matching_stamp) = {
            let mut connection = self.store.admission_connection()?;
            let transaction = connection.transaction()?;
            if crate::coordinator::coordinator_hold_open(&transaction, attempt_id)? {
                return Ok(ReworkPreparation::Deferred);
            }
            if let Err(error) = self
                .store
                .require_schedule_preparation_in(&transaction, attempt_id)
            {
                if error.is::<crate::review::SingleAgentReviewDeferred>() {
                    return Ok(ReworkPreparation::Deferred);
                }
                // A reserved intent has not touched the filesystem. Interrupted
                // materialization retains its files and the parent's claim for recovery.
                let workspace_recorded: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=?1)",
                    [attempt_id],
                    |row| row.get(0),
                )?;
                let uncertain = intent_state == "materializing"
                    || workspace_recorded
                    || destination.try_exists()?
                    || crate::workflow::single_agent_quiescence(&transaction, attempt_id).is_err();
                transaction.execute(
                    "UPDATE rework_intents SET state=?1,result_json=?2,updated_at=?3 WHERE id=?4 AND state IN ('reserved','materializing')",
                    params![if uncertain { "recovery_required" } else { "cancelled" },
                        serde_json::json!({"reason":format!("{error:#}"),"claim_retained":true,"cancellation_pending":uncertain}).to_string(),now,intent],
                )?;
                transaction.execute("UPDATE attempts SET status=?1,updated_at=?2 WHERE id=?3 AND status='materialization_pending'",
                    params![if uncertain { "needs_recovery" } else { "cancelled" },now,attempt_id])?;
                if uncertain {
                    transaction.execute("UPDATE workspaces SET state='recovery_required',updated_at=?1 WHERE attempt_id=?2 AND state='reserved'",params![now,attempt_id])?;
                    transaction.execute(
                        "UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id=?2",
                        params![now, task],
                    )?;
                }
                transaction.commit()?;
                return Err(error.context(
                    "Scheduled repair preparation was fenced; the parent claim was retained",
                ));
            }
            // Nothing is created on disk and no claim moves until every parent
            // role is proven quiescent; until then the lineage stays reserved.
            if rework_parent_blocker(&transaction, &parent)?.is_some() {
                return Ok(ReworkPreparation::Deferred);
            }
            if crate::scheduler::run_controls::wait_reason(&transaction, &task)?.is_some() {
                return Ok(ReworkPreparation::Deferred);
            }
            crate::scheduler::run_controls::reacquire(&transaction, &parent)?;
            let parent_pin = if borrowed {
                crate::workflow::validate_workspace_checkout(&transaction, &task, &child_policy)?;
                None
            } else if let Some((owner, base)) =
                crate::workspace::reservation::pin_binding(&transaction, &parent)?
            {
                if owner != task || !crate::workspace::branch::managed(&transaction, &parent)? {
                    bail!("The rework source changed before reservation.");
                }
                crate::workspace::reservation::require_source(&transaction, &task, &base)?;
                Some(base)
            } else {
                None
            };
            let eligible = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM rework_intents
                 WHERE updated_at=?1 AND id=?2 AND state=?7
                   AND new_attempt_id=?3 AND parent_attempt_id=?4 AND snapshot_id=?5
                   AND EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
                     JOIN attempts p ON p.id=a.parent_attempt_id AND p.task_id=t.id
                     WHERE a.id=?3 AND a.status='materialization_pending'
                       AND p.id=?4 AND p.status='rework_staging' AND t.id=?6
                       AND t.lifecycle='in_progress' AND t.attention='none')
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?3
                     AND c.state IN ('requested','draining')
                     AND c.kind IN ('pause_now','pause_after_role','cancel'))
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?3
                     AND c.kind IN ('manager_stop','manager_change')
                     AND c.state NOT IN ('finished','cancelled','superseded','rejected')))",
                params![
                    original_stamp,
                    intent,
                    attempt_id,
                    parent,
                    snapshot,
                    task,
                    intent_state
                ],
                |row| row.get::<_, bool>(0),
            )?;
            if !eligible {
                return Ok(ReworkPreparation::Deferred);
            }
            let prior_stamp = previous.as_ref().map(|pending| &pending.stamp);
            let matching_stamp = match (prior_stamp, intent_state.as_str()) {
                (Some(ReworkAddStamp::Materializing(stamp)), "materializing") => {
                    stamp == &original_stamp
                }
                (Some(ReworkAddStamp::PublicationHold(hold)), "reserved") if published => {
                    linked_publication_retry(&transaction, attempt_id, hold)?
                }
                _ => false,
            };
            if !rework_authority(&transaction, attempt_id)?.permits(published) {
                // The binding view disappears when the child enters recovery.
                let advance = if let Some(pending) = previous.as_ref().filter(|_| matching_stamp) {
                    let (current, _) =
                        read_reservation(&transaction, "reserved", &original_stamp, published)?;
                    current.intent_state == intent_state
                        && pending.binding == add_binding(&current, published)?
                } else {
                    false
                };
                hold_changed_publication(transaction, &intent, attempt_id, &task, &now)?;
                if advance {
                    self.advance_rework_add(attempt_id, ReworkAddStamp::PublicationHold(now))?;
                }
                bail!(PUBLICATION_CHANGED)
            }
            if intent_state == "reserved"
                && transaction.execute(
                    "UPDATE rework_intents SET state='materializing',updated_at=?1
                 WHERE id=?2 AND state='reserved' AND updated_at=?3",
                    params![now, intent, original_stamp],
                )? != 1
            {
                return Ok(ReworkPreparation::Deferred);
            }
            let inserted = transaction.execute(
                "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,
                   worktree_head,policy_json,state,created_at,updated_at)
                 SELECT ?1,a.id,?3,?4,a.base_revision,s.snapshot_base,?5,'reserved',?6,?6
                 FROM attempts a JOIN snapshots s ON s.attempt_id=a.parent_attempt_id
                 WHERE a.id=?2 AND s.id=?7 AND s.complete=1
                 ON CONFLICT(attempt_id) DO NOTHING",
                params![
                    workspace_id,
                    attempt_id,
                    identity,
                    destination.to_string_lossy(),
                    child_policy.to_string(),
                    now,
                    snapshot
                ],
            )?;
            if inserted == 1 && intent_state == "materializing" {
                bail!("The existing rework workspace reservation is missing.");
            }
            if !borrowed {
                // A replay must prove its existing owner before reservation can insert one.
                if inserted == 0 {
                    crate::workspace::branch::managed(&transaction, attempt_id)?;
                }
                crate::workspace::branch::reserve(&transaction, attempt_id, Some(&parent))?;
                let child = crate::workspace::reservation::pin_binding(&transaction, attempt_id)?;
                match (&parent_pin, child) {
                    (Some(base), Some((owner, pinned)))
                        if owner == task
                            && &pinned == base
                            && crate::workspace::branch::managed(&transaction, attempt_id)? => {}
                    (None, None)
                        if !crate::workspace::branch::managed(&transaction, attempt_id)? => {}
                    _ => bail!("The rework source changed before reservation."),
                }
            }
            let (owners, manifest) =
                read_reservation(&transaction, "reserved", reservation_stamp, published)?;
            transaction.commit()?;
            (
                owners,
                inserted == 1,
                published.then_some(manifest),
                matching_stamp,
            )
        };
        // Preserve a partial recovery record without materializing or transferring its claim.
        if reserved_workspace.intent_state != "materializing" {
            bail!("The rework intent changed while reserving its workspace.")
        }
        let reservation = |db: &Connection, state: &str| {
            read_reservation(db, state, reservation_stamp, published).map(|(binding, _)| binding)
        };
        let pending_add = PendingReworkAdd {
            binding: add_binding(&reserved_workspace, published)?,
            stamp: ReworkAddStamp::Materializing(reservation_stamp.to_owned()),
        };
        let resume = matching_stamp
            && previous
                .as_ref()
                .is_some_and(|p| p.binding == pending_add.binding);
        if resume && intent_state == "reserved" {
            self.advance_rework_add(attempt_id, pending_add.stamp.clone())?;
        }
        // The reservation is durable. A failed folder inspection must reach
        // the same recovery transaction as a failed worktree creation.
        let destination_exists = if borrowed || transferred {
            Ok(true)
        } else {
            destination.try_exists()
        };
        let fresh = matches!(destination_exists, Ok(false));
        let proven = if fresh && resume {
            let reader = self.store.independent_reader()?;
            let db = reader.lock()?;
            let (repo, _) = crate::workspace::reservation::project(&db, &task)?;
            repo.identity == identity
                && crate::workspace::branch::unregistered(&repo, &destination).is_ok()
        } else {
            inserted && previous.is_none()
        };
        let materialized = if let Err(error) = destination_exists {
            Err(error).context("Could not inspect the reserved rework folder")
        } else if (fresh && !proven) || (!fresh && previous.is_some()) {
            Err(anyhow!(
                "The interrupted workspace has no matching pre-launch reservation. Check recovery."
            ))
        } else if !fresh {
            self.reviews.verify_rework_source(&intent, &destination)
        } else {
            self.store.cleanup.running()?;
            // Under the rework guard, consume this generation's proof only
            // when the attempt is actually about to enter materialization.
            if resume {
                anyhow::ensure!(
                    self.pending_rework_adds
                        .lock()
                        .map_err(|_| anyhow!("Cannot confirm rework ownership."))?
                        .remove(attempt_id)
                        .as_ref()
                        == Some(&pending_add),
                    "Rework reservation changed."
                );
            }
            self.reviews
                .materialize_rework(&snapshot, &destination)
                .and_then(|_| {
                    if let Some(manifest) = published_manifest {
                        // Publication can change while copying the approved snapshot.
                        crate::snapshot::verify_materialized(
                            &serde_json::from_str(&manifest)?,
                            &destination,
                        )
                    } else {
                        self.reviews.verify_rework_source(&intent, &destination)
                    }
                })
        };
        if fresh
            && materialized
                .as_ref()
                .is_err_and(|e| e.is::<crate::workspace::BeforeAddBusy>())
        {
            // The lock refused the add before Git ran. Keep that evidence
            // across a failed reader open or query. The continuation must
            // still prove both the binding and absence of registration.
            self.pending_rework_adds
                .lock()
                .map_err(|_| anyhow!("Cannot retain rework ownership."))?
                .insert(attempt_id.to_owned(), pending_add);
            let reader = self.store.independent_reader()?;
            let db = reader.lock()?;
            let (repo, _) = crate::workspace::reservation::project(&db, &task)?;
            if repo.identity == identity
                && crate::workspace::branch::unregistered(&repo, &destination).is_ok()
                && reservation(&db, "reserved")? == reserved_workspace
            {
                return Ok(ReworkPreparation::Deferred);
            }
        }
        let materialized = materialized.and_then(|verified| {
            if verified && transferred {
                let reader = self.store.independent_reader()?;
                let db = reader.lock()?;
                if !crate::workspace::branch::transferred(&db, attempt_id)? {
                    bail!("The interrupted task branch transfer changed. Keep both workspaces.");
                }
                crate::workspace::setup::require_ready(&db, attempt_id)?;
            } else if verified && !borrowed {
                if published {
                    if fresh {
                        reserved_workspace.verify_isolated_checkout(&destination, &identity)?;
                    }
                    let db = self.store.lock()?;
                    if reserved_workspace.branch_generation.is_none()
                        || reservation(&db, "reserved")? != reserved_workspace
                    {
                        bail!("The rework source changed before staging.")
                    }
                }
                crate::workspace::branch::stage(&self.store, attempt_id, fresh)?;
                if !published
                    && (fresh
                        || !crate::workspace::branch::managed(&*self.store.lock()?, attempt_id)?)
                {
                    reserved_workspace.verify_isolated_checkout(&destination, &identity)?;
                }
                if !rework_authority(&*self.store.lock()?, attempt_id)?.permits(published) {
                    bail!(PUBLICATION_CHANGED)
                }
                crate::workspace::setup::prepare(&self.store, attempt_id)?;
            }
            Ok(verified)
        });
        if !matches!(&materialized, Ok(true)) {
            let reason = materialized
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_else(|| "materialized bytes did not verify".into());
            let mut connection = self.store.lock()?;
            let transaction =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let failed = chrono::Utc::now().to_rfc3339();
            let recorded = transaction.execute(
                "UPDATE rework_intents SET state='recovery_required',result_json=?1,updated_at=?2
                 WHERE id=?3 AND state='materializing'
                   AND EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
                     WHERE a.id=?4 AND a.status='materialization_pending'
                       AND t.lifecycle='in_progress' AND t.attention='none')
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?4
                     AND c.state IN ('requested','draining')
                     AND c.kind IN ('pause_now','pause_after_role','cancel'))
                   AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=?4
                     AND c.kind IN ('manager_stop','manager_change')
                     AND c.state NOT IN ('finished','cancelled','superseded','rejected'))",
                params![
                    serde_json::json!({"reason":reason.clone()}).to_string(),
                    failed,
                    intent,
                    attempt_id
                ],
            )?;
            if recorded == 1 {
                transaction.execute(
                    "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2 AND status='materialization_pending'",
                    params![failed, attempt_id],
                )?;
                transaction.execute(
                    "UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id=?2 AND lifecycle='in_progress' AND attention='none'",
                    params![failed, task],
                )?;
            } else {
                transaction.execute(
                    "UPDATE rework_intents SET result_json=?1,updated_at=?2 WHERE id=?3 AND state='materializing'",
                    params![serde_json::json!({"reason":reason.clone(),"deferred_to_pending_control":true}).to_string(),failed,intent],
                )?;
            }
            transaction.commit()?;
            self.pending_rework_adds
                .lock()
                .map_err(|_| anyhow!("Cannot clear rework ownership."))?
                .remove(attempt_id);
            bail!("rework workspace outcome requires recovery: {reason}")
        }
        let trip_policy = {
            let connection = self.store.lock()?;
            crate::workflow::attempt_family(&connection, attempt_id)?
                == crate::domain::WorkflowFamily::Trip
        };
        let materialized = if trip_policy && !transferred {
            crate::trip::materialize_project_policy(&self.store, attempt_id, &destination)
                .map(|_| ())
        } else {
            Ok(())
        };
        if let Err(error) = materialized {
            let reason = format!("TRIP policy materialization failed: {error:#}");
            let mut connection = self.store.lock()?;
            let tx =
                connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let binding = serde_json::json!({
                "intent":intent, "parent":parent, "snapshot":snapshot, "task":task,
                "claim":reserved_workspace.claim, "workspace":reserved_workspace.workspace, "reservation":reservation_stamp,
                "parent_workspace":reserved_workspace.parent_workspace, "base":reserved_workspace.base,
                "head":reserved_workspace.head, "manifest_hash":reserved_workspace.manifest_hash,
                "repository":identity, "destination":destination
            });
            if !policy_failure_owned(&tx, attempt_id, &binding)? {
                bail!("Rework ownership changed before policy failure could be recorded")
            }
            let now = Utc::now().to_rfc3339();
            let record = (|| -> Result<()> {
                if tx.execute(
                    "UPDATE rework_intents SET state='recovery_required',result_json=?1,updated_at=?2
                     WHERE id=?3 AND new_attempt_id=?4 AND state='materializing'",
                    params![serde_json::json!({"reason":reason}).to_string(),now,intent,attempt_id],
                )? != 1
                    || tx.execute(
                        "UPDATE attempts SET status='needs_recovery',updated_at=?1
                         WHERE id=?2 AND task_id=?3 AND status='materialization_pending'",
                        params![now, attempt_id, task],
                    )? != 1
                    || tx.execute(
                        "UPDATE tasks SET attention='needs_recovery',updated_at=?1
                         WHERE id=?2 AND lifecycle='in_progress' AND attention='none'",
                        params![now, task],
                    )? != 1
                {
                    bail!("Rework changed while recording policy failure")
                }
                Ok(())
            })();
            if let Err(error) = record {
                tx.rollback()?;
                // Hold publication reacquires the store. Keep rework admission locked
                // until the decision is durable for either caller.
                drop(connection);
                let failure = crate::coordinator::subject_failure(
                    error.context(reason),
                    attempt_id,
                    crate::coordinator::SubjectStep::ReworkMaterialization,
                    StepEffect::Possible,
                    serde_json::json!({"policy_write_rollback":binding}),
                );
                if matches!(source, ReworkSource::HumanReceipt) {
                    let message = format!("{failure:#}");
                    crate::coordinator::hold_failed_subject(self, failure)?;
                    bail!("{message}")
                }
                return crate::coordinator::hold_failed_subject(self, failure)
                    .map(ReworkPreparation::Held);
            }
            tx.commit()?;
            bail!("{reason}")
        }
        let lessons = crate::ledger::prepare_lessons(
            &self.store,
            attempt_id,
            crate::ledger::lesson_deadline(),
        );
        let workspace_started = std::time::Instant::now();
        let mut attachment: Option<(String, crate::workspace::branch::Owner)> = None;
        loop {
            let reader = self.store.independent_reader()?;
            let setup_binding = {
                let db = reader.lock()?;
                let binding = crate::workspace::reservation::setup_binding(&db, attempt_id)?;
                crate::workspace::setup::require_ready(&db, attempt_id)?;
                if attachment.is_some() && !crate::workspace::branch::transferred(&db, attempt_id)?
                {
                    bail!("The task branch transfer changed. Keep both workspaces.");
                }
                binding
            };
            let mut connection = self.store.admission_connection()?;
            let transaction = connection.transaction()?;
            if crate::workspace::reservation::setup_binding(&transaction, attempt_id)?
                != setup_binding
            {
                bail!("Workspace setup changed during transfer.");
            }
            if crate::coordinator::coordinator_hold_open(&transaction, attempt_id)? {
                return Ok(ReworkPreparation::Deferred);
            }
            let finished = chrono::Utc::now().to_rfc3339();
            if borrowed {
                crate::workflow::validate_workspace_checkout(&transaction, &task, &child_policy)?;
                let policy: String = transaction.query_row(
                    "SELECT policy_json FROM workspaces WHERE attempt_id=?1",
                    params![attempt_id],
                    |row| row.get(0),
                )?;
                let policy: serde_json::Value = serde_json::from_str(&policy)?;
                if policy["checkout_authorization"] != child_policy["checkout_authorization"]
                    || policy["baseline_snapshot_id"] != child_policy["baseline_snapshot_id"]
                {
                    bail!(
                        "Main rework authority or original baseline changed before claim transfer"
                    )
                }
            }
            let eligible: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM rework_intents ri
             JOIN attempts a ON a.id=ri.new_attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE ri.id=?1 AND ri.state='materializing' AND a.id=?2
               AND a.status='materialization_pending' AND t.lifecycle='in_progress'
               AND t.attention='none' AND NOT EXISTS(SELECT 1 FROM controls c
                 WHERE c.attempt_id=a.id AND c.state IN ('requested','draining')
                   AND c.kind IN ('pause_now','pause_after_role','cancel'))
               AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
                 AND c.kind IN ('manager_stop','manager_change')
                 AND c.state NOT IN ('finished','cancelled','superseded','rejected')))",
                params![intent, attempt_id],
                |row| row.get(0),
            )?;
            if let Some(blocker) = rework_parent_blocker(&transaction, &parent)? {
                let reason = format!("parent ownership changed during materialization: {blocker}");
                transaction.execute(
                "UPDATE rework_intents SET state='recovery_required',result_json=?1,updated_at=?2 WHERE id=?3 AND state='materializing'",
                params![serde_json::json!({"reason":reason,"claim_retained":true}).to_string(),finished,intent],
            )?;
                transaction.execute(
                "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2 AND status='materialization_pending'",
                params![finished, attempt_id],
            )?;
                transaction.execute(
                "UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id=?2 AND lifecycle='in_progress' AND attention='none'",
                params![finished, task],
            )?;
                transaction.commit()?;
                bail!("{reason}")
            }
            let policy_json: String = transaction.query_row(
                "SELECT policy_json FROM workspaces WHERE attempt_id=?1 AND state='reserved'",
                params![attempt_id],
                |row| row.get(0),
            )?;
            if trip_policy {
                let policy = crate::trip::validate_materialized_policy(&policy_json)?;
                if transferred {
                    crate::trip::verified_policy_paths(&destination, &policy)?;
                }
            }
            if let Err(error) = self
                .store
                .require_schedule_preparation_in(&transaction, attempt_id)
            {
                if error.is::<crate::review::SingleAgentReviewDeferred>() {
                    return Ok(ReworkPreparation::Deferred);
                }
                transaction.execute(
                "UPDATE rework_intents SET state='recovery_required',result_json=?1,updated_at=?2 WHERE id=?3 AND state='materializing'",
                params![serde_json::json!({"reason":format!("{error:#}"),"claim_retained":true,"cancellation_pending":true}).to_string(),finished,intent],
            )?;
                transaction.execute("UPDATE workspaces SET state='recovery_required',updated_at=?1 WHERE attempt_id=?2 AND state='reserved'",params![finished,attempt_id])?;
                transaction.execute("UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2 AND status='materialization_pending'",params![finished,attempt_id])?;
                transaction.execute(
                    "UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id=?2",
                    params![finished, task],
                )?;
                transaction.commit()?;
                return Err(error.context("Scheduled repair publication was fenced; materialized files and the parent claim were retained"));
            }
            if !eligible {
                return Ok(ReworkPreparation::Deferred);
            }
            if !rework_authority(&transaction, attempt_id)?.permits(published) {
                hold_changed_publication(transaction, &intent, attempt_id, &task, &finished)?;
                bail!(PUBLICATION_CHANGED)
            }
            if !borrowed {
                if crate::workspace::branch::managed(&transaction, attempt_id)? {
                    if rework_parent_blocker(&transaction, &parent)?.is_some() {
                        return Ok(ReworkPreparation::Deferred);
                    }
                    if let Some((key, owner)) = &attachment {
                        crate::workspace::branch::settle_attachment(
                            &transaction,
                            attempt_id,
                            key,
                            owner,
                        )?;
                    } else {
                        let key =
                            crate::workspace::branch::attachment_key(&transaction, attempt_id)?;
                        transaction.rollback()?;
                        drop(connection);
                        let db = reader.lock()?;
                        if crate::workspace::branch::attachment_key(&db, attempt_id)? != key
                            || reservation(&db, "reserved")? != reserved_workspace
                            || rework_parent_blocker(&db, &parent)?.is_some()
                        {
                            bail!("Rework ownership changed before branch transfer.");
                        }
                        if transferred && !crate::workspace::branch::transferred(&db, attempt_id)? {
                            bail!("The interrupted task branch transfer changed. Keep both workspaces.");
                        }
                        // The next pass records the refusal under its own writer.
                        if !rework_authority(&db, attempt_id)?.permits(published) {
                            continue;
                        }
                        let owner = crate::workspace::branch::attach_files(&db, attempt_id)?;
                        attachment = Some((key, owner));
                        continue;
                    }
                } else {
                    if attachment.is_some() {
                        bail!("Task branch ownership changed during transfer.");
                    }
                    reserved_workspace.verify_isolated_checkout(&destination, &identity)?;
                }
            }
            let workspace_changed = transaction.execute(
            "UPDATE workspaces SET state='ready',updated_at=?1 WHERE attempt_id=?2 AND id=?3 AND state='reserved'",
            params![finished, attempt_id, reserved_workspace.workspace],
        )?;
            if workspace_changed != 1 || reservation(&transaction, "ready")? != reserved_workspace {
                bail!("Rework ownership or the reviewed source changed before claim transfer.")
            }
            let moved = transaction.execute(
                "UPDATE claims SET attempt_id=?1,updated_at=?2,
                separate_workspace=CASE WHEN separate_workspace IS NOT NULL THEN ?3 END
             WHERE id=?4 AND attempt_id=?5 AND task_id=?6 AND repository_identity=?7
               AND separate_workspace IS ?8 AND state='running'",
                params![
                    attempt_id,
                    finished,
                    reserved_workspace.workspace,
                    reserved_workspace.claim,
                    parent,
                    task,
                    identity,
                    reserved_workspace.separate_workspace
                ],
            )?;
            if moved != 1 {
                if crate::workspace::branch::managed(&transaction, attempt_id)? {
                    bail!("The task branch transfer is incomplete. Keep both workspaces and retry recovery.");
                }
                let reason = "parent repository claim is not safely transferable";
                transaction.execute(
                "UPDATE rework_intents SET state='recovery_required',result_json=?1,updated_at=?2 WHERE id=?3 AND state='materializing'",
                params![serde_json::json!({"reason":reason,"claim_retained":true}).to_string(),finished,intent],
            )?;
                transaction.execute(
                "UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id=?2 AND status='materialization_pending'",
                params![finished, attempt_id],
            )?;
                transaction.execute(
                "UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id=?2 AND lifecycle='in_progress' AND attention='none'",
                params![finished, task],
            )?;
                transaction.commit()?;
                bail!("{reason}")
            }
            transaction.execute(
                "UPDATE attempts SET status='reworked',updated_at=?1 WHERE id=?2",
                params![finished, parent],
            )?;
            transaction.execute(
                "UPDATE attempts SET status='running',updated_at=?1 WHERE id=?2",
                params![finished, attempt_id],
            )?;
            transaction.execute(
            "UPDATE rework_intents SET state='completed',result_json=?1,updated_at=?2 WHERE id=?3",
            params![
                serde_json::json!({"workspace":destination,"claim_transferred":true}).to_string(),
                finished,
                intent
            ],
        )?;
            transaction.execute(
                "UPDATE tasks SET attention='none',updated_at=?1 WHERE id=?2",
                params![finished, task],
            )?;
            let workspace_elapsed = workspace_started.elapsed();
            crate::ledger::publish_workspace_lessons(
                &transaction,
                attempt_id,
                lessons,
                workspace_elapsed,
            )?;
            transaction.commit()?;
            return Ok(ReworkPreparation::Materialized);
        }
    }
}
