use super::{
    capture_file_binding, capture_live_family_bindings, copy_private, create_private_directory,
    database_family, displaced_inventory, journal_path, load_manifest, manifest_path,
    matching_restore_hold_state_in, open_sqlite_for_verification, persist_journal, read_journal,
    recorded_live_binding, require_capacity, require_restored_links, sha256_file, sync_directory,
    validate_external_references, validate_live_database_family, validate_restore_file_bindings,
    validate_restore_journal, validate_restore_source, validate_verified_retry, verify,
    verify_displaced_inventory, verify_sqlite_file, DisplacedInventory, InstanceLock, JournalMove,
    RestoreJournal, RestorePhase, HOLD_ID, JOURNAL_SCHEMA,
};
use crate::config::InstancePaths;
use crate::domain::{
    DecisionEvidenceState, DecisionOwner, DecisionPrerequisite, RestartCandidateResult,
};
use crate::store::{require_current_schema, Store};
use crate::workspace::cleanup;
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::fs;
use std::path::Path;

pub fn restore(paths: &InstancePaths, backup: &Path) -> Result<serde_json::Value> {
    validate_live_database_family(paths)?;
    crate::store::reject_incompatible_header(&paths.database)?;
    paths.create()?;
    let _lock = InstanceLock::acquire(paths)?;
    crate::delivery::reconcile::require_settled(paths)?;
    if let Some(previous) = read_journal(paths)? {
        if previous.phase == RestorePhase::Verified {
            return resume_verified_restore(paths, backup, previous);
        }
        recover_interrupted_restore_locked(paths)?;
        let recovered = read_journal(paths)?
            .ok_or_else(|| anyhow!("database restore journal disappeared during recovery"))?;
        if recovered.phase != RestorePhase::Released {
            bail!("a database restore hold already exists; release it before another restore")
        }
        let archived = paths.state.join(format!(
            "database-restore-history-{}.json",
            recovered.operation_id
        ));
        fs::rename(journal_path(paths), &archived).context("archive released restore journal")?;
        sync_directory(&paths.state)?;
    }
    validate_live_database_family(paths)?;
    let verified = verify(backup)?;
    let (_, manifest, backup_database) = load_manifest(backup)?;
    validate_restore_source(paths, &backup_database)?;
    let backup_database = fs::canonicalize(&backup_database)?;
    require_capacity(&paths.state, manifest.database_bytes.saturating_mul(2))?;
    let inventory = displaced_inventory(paths)?;

    let operation_id = uuid::Uuid::new_v4().to_string();
    let staged_database = paths.state.join(format!(".restore-{operation_id}.sqlite3"));
    copy_private(&backup_database, &staged_database)?;
    if sha256_file(&staged_database)? != manifest.database_sha256 {
        bail!("staged restore database failed SHA-256 verification")
    }
    verify_sqlite_file(&staged_database)?;
    let staged_binding = capture_file_binding(&staged_database)?;
    let live_family_before = capture_live_family_bindings(paths)?;
    let quarantine = paths.state.join("database-quarantine").join(&operation_id);
    create_private_directory(&quarantine)?;
    let moves = database_family(paths)
        .into_iter()
        .map(|source| {
            let name = source
                .file_name()
                .context("database family path has no file name")?;
            Ok(JournalMove {
                quarantine: quarantine.join(name),
                source,
                disposition: None,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let now = Utc::now().to_rfc3339();
    let mut journal = RestoreJournal {
        schema: JOURNAL_SCHEMA,
        application_id: crate::store::APPLICATION_ID,
        operation_id: operation_id.clone(),
        backup_manifest_sha256: sha256_file(&manifest_path(backup)?)?,
        backup_database_sha256: manifest.database_sha256.clone(),
        backup_database,
        staged_database,
        quarantine,
        phase: RestorePhase::Verified,
        moves,
        staged_binding,
        live_family_before,
        installed: false,
        inventory,
        release_evidence: None,
        created_at: now.clone(),
        updated_at: now,
    };
    persist_journal(paths, &journal)?;
    complete_replacement(paths, &mut journal)?;
    establish_restore_hold(paths, &journal)?;
    journal.phase = RestorePhase::Completed;
    journal.updated_at = Utc::now().to_rfc3339();
    persist_journal(paths, &journal)?;
    Ok(restore_result(&journal, &verified))
}

fn resume_verified_restore(
    paths: &InstancePaths,
    backup: &Path,
    mut journal: RestoreJournal,
) -> Result<serde_json::Value> {
    validate_verified_retry(paths, backup, &journal)?;
    let verified = verify(backup)?;
    complete_replacement(paths, &mut journal)?;
    establish_restore_hold(paths, &journal)?;
    journal.phase = RestorePhase::Completed;
    journal.updated_at = Utc::now().to_rfc3339();
    persist_journal(paths, &journal)?;
    Ok(restore_result(&journal, &verified))
}

fn restore_result(journal: &RestoreJournal, verified: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "operation_id":journal.operation_id,
        "backup":verified["backup"],
        "quarantine":journal.quarantine,
        "restore_hold":true,
        "automatic_resume":false,
        "next_action":"reconcile displaced and restored external state, then run `agentpane database release-hold` offline",
    })
}

pub fn recover_interrupted_restore_locked(paths: &InstancePaths) -> Result<()> {
    let Some(mut journal) = read_journal(paths)? else {
        return Ok(());
    };
    match journal.phase {
        RestorePhase::Verified => bail!(
            "database restore {} stopped before displacement; rerun restore after preserving the staged evidence at {}",
            journal.operation_id,
            journal.staged_database.display()
        ),
        RestorePhase::Displacing | RestorePhase::Installing => {
            complete_replacement(paths, &mut journal)?;
            establish_restore_hold(paths, &journal)?;
            journal.phase = RestorePhase::Completed;
            journal.updated_at = Utc::now().to_rfc3339();
            persist_journal(paths, &journal)
        }
        RestorePhase::HoldPending => {
            establish_restore_hold(paths, &journal)?;
            journal.phase = RestorePhase::Completed;
            journal.updated_at = Utc::now().to_rfc3339();
            persist_journal(paths, &journal)
        }
        RestorePhase::Completed => establish_restore_hold(paths, &journal),
        RestorePhase::Releasing => finish_release(paths, &mut journal),
        RestorePhase::Released => Ok(()),
    }
}

pub fn release_hold(paths: &InstancePaths) -> Result<serde_json::Value> {
    let _lock = InstanceLock::acquire(paths)?;
    recover_interrupted_restore_locked(paths)?;
    let mut journal =
        read_journal(paths)?.ok_or_else(|| anyhow!("no database restore hold exists"))?;
    if journal.phase != RestorePhase::Completed {
        bail!("database restore {} is not complete", journal.operation_id)
    }
    let store = Store::open_current_writable(&paths.database)?;
    let hold = store
        .restore_hold()?
        .ok_or_else(|| anyhow!("restore journal exists but its durable hold is missing"))?;
    crate::delivery::reconcile::startup(&store, paths)?;
    crate::delivery::reconcile::require_settled(paths)?;
    if hold["operation_id"].as_str() != Some(journal.operation_id.as_str()) {
        bail!("restore hold does not match the current restore journal")
    }
    if let DisplacedInventory::Unavailable { recorded_boot, .. } = &journal.inventory {
        let current_boot = crate::supervisor::system_boot_identity()
            .context("release requires a current valid OS boot identity")?;
        if !crate::supervisor::boot_identity_proves_reboot(recorded_boot, &current_boot) {
            bail!("displaced database inventory was unavailable; release requires a verified OS reboot after restore plus the remaining reconciliation checks (the recorded and current boot are the same or incomparable)")
        }
    } else if let DisplacedInventory::Available {
        evidence,
        recorded_boot,
    } = &journal.inventory
    {
        verify_displaced_inventory(paths, evidence, recorded_boot.as_deref())?;
    }
    let connection = store.lock()?;
    let prerequisites = restore_prerequisites(&connection, true)?;
    let blockers: Vec<_> = prerequisites
        .iter()
        .filter(|item| item.state != DecisionEvidenceState::Satisfied)
        .collect();
    if !blockers.is_empty() {
        bail!(
            "restore hold cannot be released: {}",
            blockers
                .iter()
                .map(|item| item.message.as_deref().unwrap_or(&item.code))
                .collect::<Vec<_>>()
                .join("; ")
        )
    }
    validate_external_references(&connection)?;
    drop(connection);
    journal.release_evidence = Some(serde_json::json!({
        "verified_at":Utc::now().to_rfc3339(),
        "current_boot":crate::supervisor::system_boot_identity()?,
        "process_claim_check_recovery_prerequisites":0,
        "external_references":"available",
    }));
    finish_release(paths, &mut journal)?;
    Ok(serde_json::json!({
        "operation_id":journal.operation_id,
        "restore_hold":false,
        "automatic_resume":false,
        "work_state":"paused",
        "message":"restore execution fence released; projects and tasks remain paused for explicit normal recovery",
    }))
}

pub(crate) fn settle_restored_provider_validation(
    paths: &InstancePaths,
    record_id: &str,
) -> Result<serde_json::Value> {
    let _lock = InstanceLock::acquire(paths)?;
    let journal = read_journal(paths)?.context("no database restore hold exists")?;
    if journal.phase != RestorePhase::Completed {
        bail!("database restore {} is not complete", journal.operation_id)
    }
    validate_restore_file_bindings(paths, &journal)?;
    let store = Store::open_current_writable(&paths.database)?;
    let snapshot =
        |connection: &Connection| -> Result<(String, String, String, String, String, String)> {
            require_current_schema(connection)?;
            if matching_restore_hold_state_in(connection, &journal)?.as_deref()
                != Some("attention_required")
            {
                bail!("the durable restore hold does not match the current restore journal");
            }
            connection
            .query_row(
                "SELECT r.state,s.id,i.id,b.id,s.launch_state,
                    json_array(r.detail_json,r.process_identity_json,r.updated_at,
                        s.transcript_epoch,s.status,s.process_identity_json,
                        s.recovery_root_pid,s.recovery_process_group_id,s.recovery_anchor_json,
                        s.launch_boot_identity,s.desired_running,s.exit_json,s.updated_at,
                        i.state,i.updated_at,i.finished_at,i.failure_reason,i.result_hash,
                        b.state,b.updated_at,b.finished_at,
                        (SELECT json_group_array(json_array(pid,native_start_marker,process_group_id))
                         FROM (SELECT pid,native_start_marker,process_group_id FROM session_processes
                               WHERE session_id=s.id ORDER BY pid,native_start_marker)))
                 FROM recovery_records r JOIN sessions s ON s.id=r.session_id
                 JOIN provider_validation_invocations i ON i.id=s.provider_validation_invocation_id
                 JOIN provider_validation_batches b ON b.id=i.batch_id
                 WHERE r.id=?1 AND r.attempt_id IS NULL
                   AND json_extract(r.detail_json,'$.kind')='database_restore_provider_validation'
                   AND json_extract(r.detail_json,'$.operation_id')=?2
                   AND json_extract(r.detail_json,'$.invocation_id')=i.id
                   AND json_extract(r.detail_json,'$.batch_id')=b.id
                   AND r.process_identity_json IS s.process_identity_json",
                rusqlite::params![record_id, journal.operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
            )
            .optional()?
            .with_context(|| format!("provider-validation recovery record {record_id} does not match this restore and session"))
        };
    let observed = {
        let connection = store.lock()?;
        snapshot(&connection)?
    };
    let (state, session, invocation, batch, launch_state, _) = &observed;
    let result = |already_settled| {
        serde_json::json!({
            "record_id":record_id,"operation_id":journal.operation_id,
            "session_id":session,"invocation_id":invocation,"batch_id":batch,
            "state":"resolved_quiescent","already_settled":already_settled,
        })
    };
    if state == "resolved_quiescent" {
        return Ok(result(true));
    }
    if state != "attention_required" {
        bail!("provider-validation recovery record {record_id} is {state}");
    }
    if launch_state == "reserved" {
        bail!("Cannot settle provider-validation record {record_id}: a restored pre-launch reservation cannot prove that no launch followed the backup");
    }
    let evidence = crate::recovery::verify_session_quiescent(&store, session).with_context(|| {
        format!("Cannot settle provider-validation record {record_id}. Stop the recorded process generation and retry, or retry after a verified reboot if the backup recorded its launch boot. If both identities are missing, use a backup with durable process evidence.")
    })?;
    let now = Utc::now().to_rfc3339();
    let exit = serde_json::json!({
        "observed_at":now,"process_group_quiescent":true,"restored_settlement":true,
        "verification":evidence,
    });
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if snapshot(&tx)? != observed {
        bail!(
            "provider-validation recovery record {record_id} changed during process verification"
        );
    }
    tx.execute(
        "UPDATE sessions SET status='exited',desired_running=0,launch_state='finished',
             interrupt_requested_at=NULL,exit_json=?1,updated_at=?2 WHERE id=?3",
        rusqlite::params![exit.to_string(), now, session],
    )?;
    tx.execute(
        "UPDATE provider_validation_invocations SET state='failed',result_hash=NULL,
             failure_reason='Database restore left provider delivery unknown. Local process quiescence was verified; no model result was accepted.',
             updated_at=?1,finished_at=?1 WHERE id=?2 AND batch_id=?3",
        rusqlite::params![now, invocation, batch],
    )?;
    crate::store::finish_settled_provider_batch_in(&tx, batch, &now)?;
    tx.execute(
        "UPDATE recovery_records SET state='resolved_quiescent',resolved_at=?1,updated_at=?1,
             detail_json=json_set(detail_json,'$.settlement',json(?2)) WHERE id=?3",
        rusqlite::params![now, exit.to_string(), record_id],
    )?;
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'human','database.restore.provider_validation_settled','session',?3,?4,?5)",
        rusqlite::params![uuid::Uuid::new_v4().to_string(), journal.operation_id, session, exit.to_string(), now],
    )?;
    tx.commit()?;
    Ok(result(false))
}

pub(crate) fn restore_prerequisites(
    connection: &Connection,
    observe_external: bool,
) -> Result<Vec<DecisionPrerequisite>> {
    let mut prerequisites = Vec::new();
    let mut statement = connection.prepare(
        "SELECT 'session',s.id,s.status,a.task_id FROM sessions s
           LEFT JOIN role_generations rg ON rg.id=s.role_generation_id LEFT JOIN attempts a ON a.id=rg.attempt_id
           WHERE s.status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')
         UNION ALL SELECT 'claim',c.id,c.state,c.task_id FROM claims c
           WHERE c.state IN ('reserved','launching','running','unknown','stopping')
             AND NOT (c.state='running' AND EXISTS(SELECT 1 FROM restored_parked_claims r
                 JOIN parked_claims p ON p.id=r.claim_id WHERE r.claim_id=c.id))
             AND NOT (c.state='unknown' AND EXISTS(
               SELECT 1 FROM task_end_attempts ea JOIN attempts a ON a.id=ea.attempt_id
               JOIN task_ends e ON e.task_id=ea.task_id
               JOIN recovery_records r ON r.attempt_id=a.id
               JOIN recovery_records h ON h.id='database-restore-hold'
               WHERE ea.attempt_id=c.attempt_id AND a.task_id=c.task_id AND a.status='held'
                 AND ea.phase='held' AND r.state='resolved_quiescent'
                 AND json_extract(r.detail_json,'$.held_end_id')=e.end_id
                 AND json_extract(r.detail_json,'$.operation_id')=json_extract(h.detail_json,'$.operation_id')
                 AND (json_extract(r.detail_json,'$.claim_id')=c.id
                   OR json_extract(r.detail_json,'$.kind') IN ('database_restore_session','database_restore_check'))))
         UNION ALL SELECT 'check',c.id,c.status,a.task_id FROM check_runs c JOIN attempts a ON a.id=c.attempt_id
           WHERE c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')
         UNION ALL SELECT 'freeze',f.id,f.state,a.task_id FROM freeze_intents f JOIN attempts a ON a.id=f.attempt_id WHERE f.state='recovery_required'
         UNION ALL SELECT 'recovery',r.id,r.state,a.task_id FROM recovery_records r LEFT JOIN attempts a ON a.id=r.attempt_id
           WHERE r.id!='database-restore-hold' AND r.state='attention_required'
         ORDER BY 1,2",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in rows {
        let (kind, id, state, task_id) = row?;
        prerequisites.push(DecisionPrerequisite {
            code: format!("restore.{kind}_unresolved"),
            state: DecisionEvidenceState::Missing,
            owner: DecisionOwner::Human,
            evidence: serde_json::json!({"kind":kind,"id":id,"state":state,"task_id":task_id}),
            message: Some(format!("{kind} {id} remains {state}")),
        });
    }
    let mut tasks = connection.prepare("SELECT id,lifecycle,attention FROM tasks WHERE lifecycle NOT IN ('done','cancelled') ORDER BY id")?;
    for task in tasks.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (task_id, lifecycle, attention) = task?;
        prerequisites.push(DecisionPrerequisite {
            code: "restore.affected_task".into(), state: DecisionEvidenceState::Satisfied,
            owner: DecisionOwner::Service,
            evidence: serde_json::json!({"task_id":task_id,"lifecycle":lifecycle,"attention":attention}),
            message: Some(if lifecycle == "ending" {
                format!("Task {task_id} stays stopped. Verify ownership offline and retry End after hold release.")
            } else {
                format!("task {task_id} remains paused for explicit normal recovery after hold release")
            }),
        });
    }
    let mut paths = connection
        .prepare("SELECT repository_path FROM projects UNION SELECT path FROM workspaces")?;
    for path in paths.query_map([], |row| row.get::<_, String>(0))? {
        let path = path?;
        let state = if observe_external {
            if cleanup::reference(connection, &path).unwrap_or(false) {
                DecisionEvidenceState::Satisfied
            } else {
                DecisionEvidenceState::Missing
            }
        } else {
            DecisionEvidenceState::Unknown
        };
        prerequisites.push(DecisionPrerequisite {
            code: "restore.external_reference".into(), state, owner: DecisionOwner::External,
            evidence: serde_json::json!({"path":path}),
            message: Some(format!("registered repository or workspace path {path} requires offline availability verification")),
        });
    }
    if !observe_external {
        for code in [
            "restore.journal_identity",
            "restore.completed_phase",
            "restore.displaced_inventory",
            "restore.boot_identity",
        ] {
            prerequisites.push(DecisionPrerequisite {
                code: code.into(),
                state: DecisionEvidenceState::Unknown,
                owner: DecisionOwner::External,
                evidence: serde_json::Value::Null,
                message: Some(format!(
                    "{} requires offline verification",
                    code.replace('_', " ")
                )),
            });
        }
    }
    Ok(prerequisites)
}

fn finish_release(paths: &InstancePaths, journal: &mut RestoreJournal) -> Result<()> {
    if journal.release_evidence.is_none() {
        bail!("restore release journal is missing verified reconciliation evidence")
    }
    validate_restore_file_bindings(paths, journal)?;
    crate::delivery::reconcile::require_settled(paths)?;
    if let DisplacedInventory::Available {
        evidence,
        recorded_boot,
    } = &journal.inventory
    {
        verify_displaced_inventory(paths, evidence, recorded_boot.as_deref())?;
    }
    let store = Store::open_current_writable(&paths.database)?;
    // A retained claim is still exclusive. Prove the interrupted End quiet before
    // recording release authority, including when resuming an interrupted release.
    let ends = crate::workflow::end::restore_inventory(&*store.lock()?)?;
    ends.verify(&store)?;
    if journal.phase == RestorePhase::Completed {
        journal.phase = RestorePhase::Releasing;
        journal.updated_at = Utc::now().to_rfc3339();
        persist_journal(paths, journal)?;
    }
    let mut connection = store.lock()?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_external_references(&tx)?;
    if crate::workflow::end::restore_inventory(&tx)? != ends
        || restore_prerequisites(&tx, false)?
            .iter()
            .any(|item| item.state == DecisionEvidenceState::Missing)
    {
        bail!("Restored ownership changed during verification. Recheck database recovery.")
    }
    let now = Utc::now().to_rfc3339();
    crate::workflow::end::hold_interrupted(&tx, &now)?;
    crate::workflow::start::invalidate_restored(&tx, &now)?;
    tx.execute("UPDATE projects SET queue_paused=1,updated_at=?1", [&now])?;
    crate::delivery::reconcile::release_integrated_claims(&tx, paths)?;
    require_restored_links(&tx)?;
    tx.execute("DELETE FROM restored_parked_claims", [])?;
    pause_restored_tasks(&tx, &now, true)?;
    tx.execute(
        "UPDATE sessions SET desired_running=0 WHERE desired_running!=0",
        [],
    )?;
    tx.execute("UPDATE instance_settings SET auto_resume_eligible=0,version=version+1,updated_at=?1 WHERE singleton=1 AND auto_resume_eligible!=0", [&now])?;
    tx.execute(
        "UPDATE recovery_records SET state='resolved_quiescent',resolved_at=?1,updated_at=?1
         WHERE id=?2 AND state='attention_required'",
        rusqlite::params![now, HOLD_ID],
    )?;
    tx.commit()?;
    drop(connection);
    journal.phase = RestorePhase::Released;
    journal.updated_at = Utc::now().to_rfc3339();
    persist_journal(paths, journal)
}

pub(crate) fn hold_active(store: &Store) -> Result<bool> {
    Ok(store.restore_hold()?.is_some())
}

fn complete_replacement(paths: &InstancePaths, journal: &mut RestoreJournal) -> Result<()> {
    validate_restore_journal(paths, journal)?;
    validate_restore_file_bindings(paths, journal)?;
    // Recovery can resume after the original process verified the backup.
    // Check its identity before moving any more files in this workspace.
    if matches!(
        journal.phase,
        RestorePhase::Verified | RestorePhase::Displacing | RestorePhase::Installing
    ) {
        let database = if journal.staged_database.try_exists()? {
            &journal.staged_database
        } else {
            &paths.database
        };
        require_current_schema(&open_sqlite_for_verification(database)?)?;
    }
    if journal.phase == RestorePhase::Verified {
        journal.phase = RestorePhase::Displacing;
        journal.updated_at = Utc::now().to_rfc3339();
        persist_journal(paths, journal)?;
    }
    if journal.phase == RestorePhase::Displacing {
        for index in 0..journal.moves.len() {
            validate_restore_file_bindings(paths, journal)?;
            if journal.moves[index].disposition.is_some() {
                continue;
            }
            let source = &journal.moves[index].source;
            let quarantine = &journal.moves[index].quarantine;
            if source.exists() {
                fs::rename(source, quarantine)
                    .with_context(|| format!("quarantine database file {}", source.display()))?;
                sync_directory(&journal.quarantine)?;
                sync_directory(&paths.state)?;
                journal.moves[index].disposition = Some("moved".to_owned());
            } else if quarantine.exists() {
                journal.moves[index].disposition = Some("moved".to_owned());
            } else {
                journal.moves[index].disposition = Some("absent".to_owned());
            }
            journal.updated_at = Utc::now().to_rfc3339();
            persist_journal(paths, journal)?;
        }
        validate_restore_file_bindings(paths, journal)?;
        journal.phase = RestorePhase::Installing;
        journal.updated_at = Utc::now().to_rfc3339();
        persist_journal(paths, journal)?;
    }
    if journal.phase == RestorePhase::Installing {
        validate_restore_file_bindings(paths, journal)?;
        if !journal.installed {
            if journal.staged_database.exists() {
                fs::rename(&journal.staged_database, &paths.database)
                    .context("install restored database")?;
                sync_directory(&paths.state)?;
            } else if !paths.database.exists() {
                bail!("restore install is ambiguous: both staged and live databases are missing")
            }
            validate_restore_file_bindings(paths, journal)?;
            verify_sqlite_file(&paths.database)?;
            if sha256_file(&paths.database)? != journal.backup_database_sha256 {
                bail!("installed restore database does not match the verified backup")
            }
            validate_restore_file_bindings(paths, journal)?;
            journal.installed = true;
            journal.updated_at = Utc::now().to_rfc3339();
            persist_journal(paths, journal)?;
        }
        validate_restore_file_bindings(paths, journal)?;
        journal.phase = RestorePhase::HoldPending;
        journal.updated_at = Utc::now().to_rfc3339();
        persist_journal(paths, journal)?;
    }
    Ok(())
}

pub(super) fn pause_restored_tasks(db: &Connection, now: &str, release: bool) -> Result<()> {
    // A frozen source keeps the exact review or pause state in its parking proof.
    db.execute(
        "UPDATE tasks SET attention=CASE WHEN ?2 THEN 'paused'
            WHEN attention='none' THEN 'pause_requested' ELSE attention END,updated_at=?1
         WHERE lifecycle NOT IN ('done','cancelled') AND NOT EXISTS(
            SELECT 1 FROM target_links WHERE source_task_id=tasks.id AND disposition!='retired')",
        rusqlite::params![now, release],
    )?;
    Ok(())
}

fn establish_restore_hold(paths: &InstancePaths, journal: &RestoreJournal) -> Result<()> {
    validate_restore_file_bindings(paths, journal)?;
    crate::service::ownership::restored_database(
        paths,
        recorded_live_binding(journal, &paths.database).map(|b| (b.device, b.inode)),
        (journal.staged_binding.device, journal.staged_binding.inode),
    )?;
    // Until the hold commits, recovery requires the exact installed backup bytes.
    Store::open_current_writable_with(&paths.database, |tx| {
        record_restore_hold(tx, paths, journal)
    })?;
    Ok(())
}

fn record_restore_hold(
    tx: &Transaction<'_>,
    paths: &InstancePaths,
    journal: &RestoreJournal,
) -> Result<()> {
    require_current_schema(tx)?;
    // An older snapshot must never reinstate unattended task access.
    let first = matching_restore_hold_state_in(tx, journal)?.is_none();
    if first {
        tx.execute(
            "UPDATE task_access_grants SET state='expired' WHERE state IN ('queued','active')",
            [],
        )?;
    }
    let now = Utc::now().to_rfc3339();
    let mut scheduled_repair_deliveries = Vec::<String>::new();
    let detail = serde_json::json!({
        "kind":"database_restore_hold",
        "operation_id":journal.operation_id.as_str(),
        "backup_database_sha256":journal.backup_database_sha256.as_str(),
        "quarantine":&journal.quarantine,
        "inventory":&journal.inventory,
        "automatic_resume":false,
        "release":"offline_only",
    });
    tx.execute(
        "INSERT INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
         VALUES(?1,NULL,NULL,'attention_required',?2,?3,?3)
         ON CONFLICT(id) DO UPDATE SET session_id=NULL,attempt_id=NULL,state='attention_required',
           process_identity_json=NULL,detail_json=excluded.detail_json,resolved_at=NULL,
           created_at=CASE
             WHEN json_extract(recovery_records.detail_json,'$.operation_id')=
                  json_extract(excluded.detail_json,'$.operation_id')
             THEN recovery_records.created_at ELSE excluded.created_at END,
           updated_at=excluded.updated_at",
        rusqlite::params![HOLD_ID, detail.to_string(), now],
    )?;
    tx.execute(
        "UPDATE recovery_records SET state='resolved_superseded',resolved_at=?1,updated_at=?1
         WHERE id!=?2 AND state='attention_required'
           AND json_extract(detail_json,'$.kind') IN (
             'database_restore_session','database_restore_check',
             'database_restore_claim','database_restore_freeze','database_restore_preparation',
             'database_restore_provider_validation')
           AND COALESCE(json_extract(detail_json,'$.operation_id'),'')!=?3",
        rusqlite::params![now, HOLD_ID, journal.operation_id],
    )?;
    crate::delivery::reconcile::restore_history(tx, paths)?;
    cleanup::restore(tx, paths)?;
    tx.execute(
        "DELETE FROM restored_parked_claims WHERE ?1 OR NOT EXISTS(
            SELECT 1 FROM claims c JOIN target_links l ON l.source_task_id=c.task_id
            WHERE c.id=restored_parked_claims.claim_id AND l.disposition!='retired')",
        [first],
    )?;
    let candidates = tx
        .prepare(
            "SELECT c.id FROM claims c JOIN task_branch_owners o
        ON o.attempt_id=c.attempt_id AND o.task_id=c.task_id WHERE c.state='running' AND o.state='owned'
        AND (?1 OR NOT EXISTS(SELECT 1 FROM target_links WHERE source_task_id=c.task_id AND disposition!='retired'))",
        )?
        .query_map([first], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for claim in candidates {
        if let Ok(proof) = cleanup::parked(tx, &claim) {
            tx.execute(
                "UPDATE claims SET parked_generation=(SELECT proof FROM parkable_claims WHERE id=?1)
                 WHERE id=?1 AND parked_generation IS NULL",
                [&claim],
            )?;
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM parked_claims WHERE id=?1)",
                [&claim],
                |row| row.get::<_, bool>(0),
            )? {
                continue;
            }
            tx.execute(
                "INSERT INTO restored_parked_claims VALUES(?1,?2)",
                rusqlite::params![claim, proof],
            )?;
        }
    }
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
         SELECT ?1 || ':session:' || s.id,s.id,rg.attempt_id,'attention_required',s.process_identity_json,
                json_object('kind','database_restore_session','operation_id',?1,'automatic_signal',0),?2,?2
         FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         WHERE s.status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')",
        rusqlite::params![journal.operation_id, now],
    )?;
    // Spent schedule fences need fresh recovery even after exit or failed launch,
    // independently of terminal attempt state or a surviving claim.
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
         SELECT ?1 || ':session:' || s.id,s.id,rg.attempt_id,'attention_required',s.process_identity_json,
                json_object('kind','database_restore_session','operation_id',?1,'automatic_signal',0),?2,?2
         FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
         JOIN recipe_schedule_fires f ON f.id=s.schedule_occurrence_id
           AND f.attempt_id=rg.attempt_id AND f.authorization_id=s.schedule_authorization_id
         WHERE f.authorization_id IS NOT NULL AND f.invocations_spent>0
           AND f.outcome IN ('waiting','reserved','running','stop_requested','recovery_required')",
        rusqlite::params![journal.operation_id, now],
    )?;
    let repairs = {
        let mut statement = tx.prepare(
            "SELECT f.id,r.child_attempt_id,r.delivery_id,r.rework_intent_id,i.state,
                    json_object('operation_id',?1,'occurrence_id',f.id,'intent_id',i.id,
                      'parent_attempt_id',i.parent_attempt_id,'child_attempt_id',i.new_attempt_id,
                      'delivery_id',r.delivery_id,'snapshot_id',r.snapshot_id)
             FROM single_agent_repair_receipts r JOIN rework_intents i ON i.id=r.rework_intent_id
             JOIN recipe_schedule_fires f ON f.attempt_id=r.root_attempt_id
             WHERE f.invocations_spent>0
               AND f.outcome IN ('waiting','reserved','running','stop_requested','recovery_required')",
        )?;
        let rows = statement
            .query_map([&journal.operation_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (occurrence, child, delivery, intent, state, preparation) in repairs {
        if !crate::recipes::schedule_attempt_member_in(tx, &occurrence, &child)? {
            continue;
        }
        scheduled_repair_deliveries.push(delivery);
        let preparation = serde_json::from_str::<serde_json::Value>(&preparation)?.to_string();
        if !matches!(
            state.as_str(),
            "reserved" | "materializing" | "recovery_required"
        ) {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO recovery_records(id,attempt_id,state,detail_json,created_at,updated_at)
             VALUES(?1||':preparation:'||?2,?3,'attention_required',
               json_object('kind','database_restore_preparation','operation_id',?1,
                 'preparation',json(?4),'automatic_signal',0),?5,?5)",
            rusqlite::params![journal.operation_id,intent,child,preparation,now],
        )?;
        tx.execute(
            "UPDATE rework_intents SET state='recovery_required',
               result_json=json_set(result_json,'$.cancellation_pending',json('true'),
                 '$.restore_preparation',json(?1)),updated_at=?2 WHERE id=?3",
            rusqlite::params![preparation, now, intent],
        )?;
    }
    let submissions = {
        let mut statement = tx.prepare(
            "SELECT s.id,rg.attempt_id,f.id FROM sessions s
             JOIN role_generations rg ON rg.id=s.role_generation_id
             JOIN recipe_schedule_fires f ON f.id=s.schedule_occurrence_id
               AND f.authorization_id=s.schedule_authorization_id
             WHERE f.invocations_spent>0
               AND f.outcome IN ('waiting','reserved','running','stop_requested','recovery_required')",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (session, attempt, occurrence) in submissions {
        // Copied occurrence bindings cannot establish repair membership.
        if crate::recipes::schedule_attempt_member_in(tx, &occurrence, &attempt)? {
            tx.execute(
                "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,
                     process_identity_json,detail_json,created_at,updated_at)
                 SELECT ?1||':session:'||id,id,?3,'attention_required',process_identity_json,
                     json_object('kind','database_restore_session','operation_id',?1,'automatic_signal',0),?4,?4
                 FROM sessions WHERE id=?2",
                rusqlite::params![journal.operation_id, session, attempt, now],
            )?;
        }
    }
    tx.execute(
        "UPDATE sessions SET status='recovery_required',desired_running=0,updated_at=?2
         WHERE status NOT IN ('exited','recovery_required','launch_reserved','launching','running') AND EXISTS(
           SELECT 1 FROM recovery_records r WHERE r.id=?1 || ':session:' || sessions.id
             AND r.session_id=sessions.id AND r.state='attention_required')",
        rusqlite::params![journal.operation_id, now],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
         SELECT ?1 || ':check:' || c.id,NULL,c.attempt_id,'attention_required',
                json_object('kind','database_restore_check','operation_id',?1,'check_id',c.id,'automatic_signal',0),?2,?2
         FROM check_runs c
         WHERE c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')",
        rusqlite::params![journal.operation_id, now],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,process_identity_json,detail_json,created_at,updated_at)
         SELECT ?1 || ':claim:' || c.id,NULL,c.attempt_id,'attention_required',c.process_identity_json,
                json_object('kind','database_restore_claim','operation_id',?1,'claim_id',c.id,
                  'prior_state',c.state,'automatic_signal',0),?2,?2
         FROM claims c
         WHERE c.state IN ('reserved','launching','running','unknown','stopping')
           AND NOT EXISTS(SELECT 1 FROM restored_parked_claims WHERE claim_id=c.id)
           AND NOT EXISTS(
             SELECT 1 FROM recovery_records r JOIN task_end_attempts ea ON ea.attempt_id=r.attempt_id
             JOIN task_ends e ON e.task_id=ea.task_id
             WHERE r.attempt_id=c.attempt_id AND r.state='resolved_quiescent' AND ea.phase='held'
               AND json_extract(r.detail_json,'$.operation_id')=?1
               AND json_extract(r.detail_json,'$.held_end_id')=e.end_id
               AND json_extract(r.detail_json,'$.kind') IN ('database_restore_session','database_restore_check'))
           AND NOT EXISTS(
             SELECT 1 FROM sessions s JOIN role_generations rg ON rg.id=s.role_generation_id
             WHERE rg.attempt_id=c.attempt_id
               AND (s.status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')
                 OR EXISTS(SELECT 1 FROM recovery_records r
                   WHERE r.id=?1 || ':session:' || s.id AND r.session_id=s.id
                     AND r.state='attention_required')))
           AND NOT EXISTS(
             SELECT 1 FROM check_runs check_run WHERE check_run.attempt_id=c.attempt_id
               AND check_run.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))",
        rusqlite::params![journal.operation_id, now],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,detail_json,created_at,updated_at)
         SELECT ?1 || ':freeze:' || freeze.id,NULL,freeze.attempt_id,'attention_required',
                json_object('kind','database_restore_freeze','operation_id',?1,'freeze_id',freeze.id,'automatic_signal',0),?2,?2
         FROM freeze_intents freeze WHERE freeze.state IN ('reserved','capturing','recovery_required')",
        rusqlite::params![journal.operation_id, now],
    )?;
    tx.execute(
        "UPDATE sessions SET status='recovery_required',desired_running=0,updated_at=?1
         WHERE role_generation_id IS NOT NULL
           AND status IN ('launch_reserved','launching','running','interrupt_requested')",
        [&now],
    )?;
    tx.execute("UPDATE check_runs SET status='recovery_required' WHERE status IN ('launch_reserved','running','launch_ambiguous')", [])?;
    tx.execute("UPDATE claims SET state='unknown',updated_at=?1 WHERE state IN ('reserved','launching','running','stopping')
        AND NOT EXISTS(SELECT 1 FROM restored_parked_claims WHERE claim_id=claims.id)", [&now])?;
    tx.execute("UPDATE attempts SET status='needs_recovery',updated_at=?1 WHERE id IN (SELECT attempt_id FROM recovery_records WHERE state='attention_required' AND attempt_id IS NOT NULL)", [&now])?;
    tx.execute("UPDATE tasks SET attention='needs_recovery',updated_at=?1 WHERE id IN (SELECT task_id FROM attempts WHERE status='needs_recovery')", [&now])?;
    tx.execute(
        "UPDATE recipe_schedule_stop_targets SET restore_invalidated_at=COALESCE(restore_invalidated_at,?1)",
        [&now],
    )?;
    tx.execute("UPDATE recipe_schedule_authorizations SET restore_invalidated_at=COALESCE(restore_invalidated_at,?1),
        revoked_at=COALESCE(revoked_at,?1),revoked_by=COALESCE(revoked_by,'database_restore'),
        revocation_reason=COALESCE(revocation_reason,'Database restore invalidated prior schedule authority')", [&now])?;
    // Preserve the historical mode and grant reference without renewing authority.
    tx.execute("UPDATE recipe_schedules SET paused=1,next_fire_utc=NULL,version=version+1,updated_at=?1 WHERE mode IN ('run_authorized_research','run_authorized_recipe') OR active_authorization_id IS NOT NULL", [&now])?;
    tx.execute("UPDATE recipe_schedule_fires SET outcome=CASE WHEN invocations_spent=0 THEN 'held' ELSE 'recovery_required' END,
        reason='Database restore invalidated launch and signal authority; reconcile exact identities before recovery'
        WHERE authorization_id IS NOT NULL AND outcome IN ('waiting','reserved','running','stop_requested','recovery_required')", [])?;
    tx.execute(
        "UPDATE role_credentials SET revoked_at=COALESCE(revoked_at,?1)",
        [&now],
    )?;
    tx.execute("UPDATE permission_rules SET revoked_at=COALESCE(revoked_at,?1),revoked_by=COALESCE(revoked_by,'database_restore'),revoke_reason=COALESCE(revoke_reason,'database restore invalidated prior authority')", [&now])?;
    tx.execute("UPDATE trip_check_permission_rules SET revoked_at=COALESCE(revoked_at,?1),revoked_by=COALESCE(revoked_by,'database_restore'),revoke_reason=COALESCE(revoke_reason,'database restore invalidated prior authority')", [&now])?;
    tx.execute(
        "UPDATE trip_check_authorizations SET consumed_at=COALESCE(consumed_at,?1)",
        [&now],
    )?;
    tx.execute("UPDATE permission_requests SET state='expired',decision_kind=COALESCE(decision_kind,'expired'),decision_actor=COALESCE(decision_actor,'database_restore'),decision_reason=COALESCE(decision_reason,'database restore invalidated pending authority'),decided_at=COALESCE(decided_at,?1),revision=revision+1,updated_at=?1 WHERE state IN ('pending','approved_once','approved_rule')", [&now])?;
    tx.execute(
        "UPDATE input_leases SET revoked_at=COALESCE(revoked_at,?1),updated_at=?1",
        [&now],
    )?;
    // Preserve positive nondelivery for unspent reservations. Conflicting consumption stays fenced.
    tx.execute("UPDATE launch_permits SET state='released_nondelivery'
        WHERE state IN ('issued','reserved') AND consumed_at IS NULL AND consumed_generation_id IS NULL", [])?;
    tx.execute("UPDATE launch_permits SET state='released',consumed_at=COALESCE(consumed_at,?1) WHERE state IN ('issued','reserved')", [&now])?;
    tx.execute("UPDATE instance_settings SET auto_resume_eligible=0,version=version+1,updated_at=?1 WHERE singleton=1 AND auto_resume_eligible!=0", [&now])?;
    crate::workflow::end::hold_interrupted(tx, &now)?;
    crate::workflow::start::invalidate_restored(tx, &now)?;
    tx.execute("UPDATE projects SET queue_paused=1,updated_at=?1", [&now])?;
    pause_restored_tasks(tx, &now, false)?;
    let restart_candidates = {
        let mut statement = tx.prepare(
            "SELECT session_id,state,result_json FROM restart_candidates
             WHERE state NOT IN ('resumed','released_fresh_dispatch','cancelled')",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for (session_id, state, result_json) in restart_candidates {
        let mut result = RestartCandidateResult::parse(&result_json)?;
        result.validate_candidate_state(&state, &session_id)?;
        result.restart.terminalize_batch();
        result.set(
            "restore_cancellation",
            serde_json::json!({"operation_id":journal.operation_id.as_str()}),
        );
        tx.execute(
            "UPDATE restart_candidates SET state='cancelled',
                    reason='database restore requires explicit normal recovery',result_json=?1,updated_at=?2
             WHERE session_id=?3 AND state NOT IN ('resumed','released_fresh_dispatch','cancelled')",
            rusqlite::params![result.encode()?, now, session_id],
        )?;
    }
    tx.execute("UPDATE guidance_messages SET state='abandoned',reason='database restore invalidated ambiguous or in-flight delivery' WHERE state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown')", [])?;
    tx.execute("UPDATE review_requests SET delivery_state='abandoned',updated_at=?1 WHERE delivery_state IN ('reserved','launching','delivered','ambiguous')", [&now])?;
    tx.execute(
        "UPDATE controls SET state='cancelled',updated_at=?1 WHERE state='requested'",
        [&now],
    )?;
    tx.execute(
        &format!(
            "UPDATE switch_intents SET state='cancelled',updated_at=?1 WHERE state NOT IN {}",
            crate::store::SWITCH_SETTLED_STATES_SQL,
        ),
        [&now],
    )?;
    tx.execute("UPDATE rework_intents SET state='failed',result_json=json_set(result_json,'$.restore_hold','database restore invalidated prior transition authority'),updated_at=?1 WHERE state NOT IN ('completed','failed','cancelled') AND COALESCE(json_extract(result_json,'$.restore_preparation.operation_id'),'')!=?2", rusqlite::params![now,journal.operation_id])?;
    tx.execute("UPDATE trip_setup_permits SET state='revoked',consumed_at=COALESCE(consumed_at,?1) WHERE state='issued'", [&now])?;
    tx.execute("UPDATE trip_runtime_admissions SET state='failed',failure_reason='database restore invalidated prior runtime authority',updated_at=?1 WHERE state IN ('pending_approval','authorized','running','awaiting_publication')", [&now])?;
    tx.execute("UPDATE trip_runtime_probes SET state='failed',failure_reason='database restore invalidated prior runtime authority',updated_at=?1 WHERE state IN ('pending_approval','authorized','running','awaiting_resume','evidence_recorded')", [&now])?;
    tx.execute("UPDATE freeze_intents SET state='recovery_required',error='database restore requires explicit recovery',updated_at=?1 WHERE state IN ('reserved','capturing')", [&now])?;
    tx.execute("UPDATE cmux_session_surfaces SET surface_state='lost',attachment_state='ended',actual_input_state='lost',last_error='database restore invalidated prior presentation binding',updated_at=?1 WHERE surface_state IN ('opening','open','unknown')", [&now])?;
    tx.execute("UPDATE cmux_task_workspaces SET state='retired',last_error='database restore invalidated prior workspace binding',updated_at=?1 WHERE state IN ('opening','open','unknown')", [&now])?;
    tx.execute(
        "INSERT OR IGNORE INTO recovery_records(id,session_id,attempt_id,state,
             process_identity_json,detail_json,created_at,updated_at)
         SELECT ?1||':provider_validation:'||s.id,s.id,NULL,'attention_required',
             s.process_identity_json,json_object('kind','database_restore_provider_validation',
                 'operation_id',?1,'invocation_id',i.id,'batch_id',i.batch_id,'automatic_signal',0),?2,?2
         FROM sessions s JOIN provider_validation_invocations i ON s.provider_validation_invocation_id=i.id
         WHERE s.status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')
            OR i.state IN ('reserved','running','cancel_requested','delivery_unknown')",
        rusqlite::params![journal.operation_id, now],
    )?;
    tx.execute(
        "UPDATE sessions SET status='recovery_required',desired_running=0,updated_at=?1
         WHERE provider_validation_invocation_id IS NOT NULL
           AND status IN ('launch_reserved','launching','running','interrupt_requested')",
        [&now],
    )?;
    tx.execute(
        "UPDATE workflow_check_authorizations SET consumed_at=COALESCE(consumed_at,?1)",
        [&now],
    )?;
    tx.execute("UPDATE provider_validation_invocations SET state='cancelled',failure_reason='database restore cancelled a provider check that had not started',updated_at=?1,finished_at=?1 WHERE state='pending'", [&now])?;
    // A restored record cannot prove whether its provider call ran.
    tx.execute("UPDATE provider_validation_invocations SET state='delivery_unknown',failure_reason='database restore cannot show whether this provider check ran; check the provider before validating again',updated_at=?1 WHERE state IN ('reserved','running','cancel_requested')", [&now])?;
    crate::store::finish_settled_provider_batches_in(tx, &now)?;
    tx.execute("UPDATE history_pane_views SET state='unknown',failure_reason='database restore cannot show whether this history pane opened; check cmux before opening another history pane',updated_at=?1 WHERE state='reserved'", [&now])?;
    crate::knowledge::invalidate_restored_observations_in(tx, &journal.operation_id)?;
    // Restoring cannot restore knowledge of external delivery or candidate
    // bytes. Preserve every spent reservation and repair receipt.
    tx.execute("UPDATE single_agent_review_deliveries SET state='abandoned',reason='Database restore invalidated the delivery and its external materialization; allowance remains spent',updated_at=?1 WHERE state!='abandoned' AND result_binding_id IN (SELECT id FROM workflow_result_bindings WHERE state!='accepted') AND id NOT IN (SELECT value FROM json_each(?2))",rusqlite::params![now,serde_json::to_string(&scheduled_repair_deliveries)?])?;
    tx.execute("UPDATE workflow_result_bindings SET state='review_blocked',state_reason='Database restore requires review recovery; no new review allowance was granted',updated_at=?1 WHERE state IN ('awaiting_review','review_running','review_changes_requested') OR (state='awaiting_human' AND id IN (SELECT result_binding_id FROM single_agent_review_deliveries WHERE state='abandoned'))",[&now])?;
    tx.execute("UPDATE attempts SET phase='review_blocked',status='needs_input',updated_at=?1 WHERE id IN (SELECT attempt_id FROM workflow_result_bindings WHERE state='review_blocked') AND status!='done' AND id NOT IN (SELECT attempt_id FROM task_end_attempts) AND NOT EXISTS(SELECT 1 FROM recovery_records r WHERE r.attempt_id=attempts.id AND r.state='attention_required')",[&now])?;
    Ok(())
}
