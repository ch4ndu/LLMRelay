use super::*;
use journal::Record;

pub(super) fn write(db: &Connection, r: &Record) -> Result<()> {
    let raw = serde_json::to_string(r)?;
    let saved:Option<String>=db.query_row("SELECT result_json FROM operation_receipts
        WHERE operation_id=?1 AND actor_key=?2 AND operation_kind='pull_request_v5' AND request_hash=?3",
        params![r.id,r.target.task_id,r.request],|row|row.get(0)).optional()?;
    if let Some(saved) = saved {
        if saved == raw {
            return Ok(());
        }
        let old: Record = serde_json::from_str(&saved)?;
        ensure!(
            old.instance == r.instance
                && old.id == r.id
                && old.prior == r.prior
                && old.action == r.action
                && old.method == r.method
                && old.registration == r.registration
                && old.branch == r.branch
                && old.target_branch == r.target_branch
                && old.actor == r.actor
                && old.actor_id == r.actor_id
                && old.visibility == r.visibility
                && old.text_hash == r.text_hash
                && old.pr_id.is_none_or(|id| r.pr_id == Some(id)
                    && old.pr_node == r.pr_node
                    && old.number == r.number)
                && (old.published == r.published || r.published.as_ref() == Some(&r.head))
                && old.can_advance_to(r)
                && old.sequence == r.sequence
                && old.target == r.target
                && old.preview == r.preview
                && old.request == r.request
                && old.repository == r.repository
                && old.repository_identity == r.repository_identity
                && old.generation == r.generation
                && old.repo_node == r.repo_node
                && old.repo_id == r.repo_id
                && old.head == r.head
                && old.base == r.base
                && old.selected_input == r.selected_input
                && old.target_head == r.target_head
                && old.progress.len() < r.progress.len()
                && r.progress.starts_with(&old.progress),
            "Publication history conflicts with the saved receipt."
        );
    }
    let changed=db.execute("INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
        VALUES(?1,?2,'pull_request_v5',?3,?4,?5) ON CONFLICT(operation_id,actor_key,operation_kind) DO UPDATE SET result_json=excluded.result_json
        WHERE operation_kind='pull_request_v5' AND actor_key=excluded.actor_key AND request_hash=excluded.request_hash
        AND result_json!=excluded.result_json",params![r.id,r.target.task_id,r.request,raw,chrono::Utc::now().to_rfc3339()])?;
    ensure!(changed == 1, "Publication receipt conflict.");
    // Restored receipts preserve history. Only restore recovery can resolve displaced owners.
    if r.integration.is_some() && !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold'
          AND state='attention_required' AND json_extract(detail_json,'$.kind')='database_restore_hold')",
        [], |row| row.get::<_, bool>(0),
    )? {
        let updated=db.execute("UPDATE claims SET state='complete',updated_at=?1
            WHERE task_id=?2 AND attempt_id=?3 AND state='running'
            AND EXISTS(SELECT 1 FROM attempts a JOIN snapshots s ON s.id=a.accepted_snapshot_id
              JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=s.workspace_id
              WHERE a.id=?3 AND a.task_id=?2 AND a.status='done' AND a.human_acceptance_at IS NOT NULL
              AND s.id=?4 AND s.attempt_id=a.id AND s.complete=1 AND s.manifest_hash=?5
              AND a.candidate_hash=?5 AND s.candidate_head=?6 AND o.head=?6 AND o.state='owned' AND o.generation=?7
              AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=?2))",
            params![chrono::Utc::now().to_rfc3339(),r.target.task_id,r.target.attempt_id,r.target.snapshot_id,r.target.candidate_hash,r.head,r.generation])?;
        // A backup can predate the entire attempt. Preserve its receipt without creating a claim.
        ensure!(updated==1 || db.query_row("SELECT NOT EXISTS(SELECT 1 FROM attempts WHERE id=?2)
            OR EXISTS(SELECT 1 FROM claims WHERE task_id=?1 AND attempt_id=?2 AND state='complete')",
            params![r.target.task_id,r.target.attempt_id],|row|row.get::<_,bool>(0))?,"Check the merged task reservation.");
    }
    db.execute("UPDATE state_revision SET revision=revision+1", [])?;
    Ok(())
}

pub(super) fn staged_rework(db: &Connection, r: &Record) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM rework_intents i JOIN attempts a ON a.id=i.new_attempt_id
         WHERE i.operation_id=?1 AND i.parent_attempt_id=?2 AND i.snapshot_id=?3
           AND a.task_id=?4 AND a.parent_attempt_id=i.parent_attempt_id)",
        params![
            r.id,
            r.target.attempt_id,
            r.target.snapshot_id,
            r.target.task_id
        ],
        |row| row.get::<_, bool>(0),
    )?)
}

pub(super) fn history(store: &Store, paths: &InstancePaths) -> Result<Vec<Record>> {
    let mut entries = journal::entries(paths)?;
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    for r in &mut entries {
        // Only a committed child and intent establish a local rework.
        if r.action == "rework" && matches!(r.state.as_str(), "interrupted" | "rework") {
            let staged = staged_rework(&tx, r)?;
            if staged && r.state == "interrupted" {
                r.persist(paths,"rework","Changes requested locally. Resume the paused task to start work. The pull request is unchanged.")?;
            } else if !staged
                && (r.state == "interrupted"
                    || tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND task_id=?2)",
                        params![r.target.attempt_id, r.target.task_id],
                        |row| row.get::<_, bool>(0),
                    )?)
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rework_intents WHERE operation_id=?1)
                 OR EXISTS(SELECT 1 FROM attempts WHERE parent_attempt_id=?2)
                 OR EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1)",
                    params![r.id, r.target.attempt_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                r.persist(paths,"failed","No local revision was saved. Review the pull request again to request changes.")?;
            }
        }
        write(&tx, r)?
    }
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM operation_receipts WHERE operation_kind IN
        ('pull_request_v5','taskdeck_delivery_pending','taskdeck_delivery_v5')",
        [],
        |r| r.get(0),
    )?;
    ensure!(
        count == entries.len() as i64,
        "Publication records are missing. Keep the original instance."
    );
    tx.commit()?;
    Ok(entries)
}

pub(crate) fn startup(store: &Store, paths: &InstancePaths) -> Result<()> {
    if !paths.root.join("pull-requests").try_exists()? {
        return history(store, paths).map(|_| ());
    }
    let _lock = acquire(&paths.artifacts)?;
    history(store, paths)?;
    Ok(())
}

pub(crate) fn require_settled(paths: &InstancePaths) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    ensure!(
        !paths.root.join("delivery").try_exists()?
            && !journal::entries(paths)?
                .iter()
                .rev()
                .any(|r| seen.insert(r.target.task_id.clone()) && r.pending()),
        "Refresh interrupted publication before changing this instance."
    );
    Ok(())
}

pub(super) fn verified(app: &Application) -> Result<Vec<Record>> {
    ensure!(
        !app.paths.root.join("delivery").try_exists()?,
        "Check legacy delivery history."
    );
    let entries = journal::entries(&app.paths)?;
    let reader = app.store.independent_reader()?;
    let mut db = reader.lock()?;
    let tx = db.transaction()?;
    let count: usize = tx.query_row(
        "SELECT count(*) FROM operation_receipts WHERE operation_kind IN
        ('pull_request_v5','taskdeck_delivery_pending','taskdeck_delivery_v5')",
        [],
        |r| r.get(0),
    )?;
    ensure!(count == entries.len(), "Check publication history.");
    let mut statement = tx.prepare("SELECT result_json FROM operation_receipts
        WHERE operation_id=?1 AND actor_key=?2 AND operation_kind='pull_request_v5' AND request_hash=?3")?;
    for r in &entries {
        let saved: String =
            statement.query_row(params![r.id, r.target.task_id, r.request], |row| row.get(0))?;
        ensure!(
            saved == serde_json::to_string(r)?,
            "Refresh publication history."
        );
    }
    Ok(entries)
}

pub(crate) fn cleanup_binding(
    db: &Connection,
    paths: &InstancePaths,
    task: &str,
) -> Result<(String, bool)> {
    Application::require_mobile_settled(db, Some(task))?;
    let binding = cleanup_history(db, paths, task)?;
    if binding.1 {
        let snapshot: String = db.query_row(
            "SELECT a.accepted_snapshot_id FROM attempts a
            JOIN task_branch_owners o ON o.attempt_id=a.id AND o.state='owned' WHERE a.task_id=?1",
            [task],
            |r| r.get(0),
        )?;
        ensure!(
            dependencies::recorded(db, &snapshot)?,
            "Verify the accepted merge before cleanup."
        );
    }
    Ok(binding)
}

fn unpublished(history: &[&Record]) -> Result<bool> {
    let mut records = history.iter().copied();
    while let Some(record) = records.next() {
        if record.proven_unpublished() {
            continue;
        }
        // Only the very next operation for this task can resolve a stopped create hook.
        let Some(refresh) = records.next() else {
            return Ok(false);
        };
        if !refresh.recovers_create(record)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn cleanup_history(
    db: &Connection,
    paths: &InstancePaths,
    task: &str,
) -> Result<(String, bool)> {
    let entries = journal::entries(paths)?;
    let mut history = Vec::new();
    for record in entries.iter().filter(|r| r.target.task_id == task) {
        ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1
            AND actor_key=?2 AND operation_kind='pull_request_v5' AND request_hash=?3 AND result_json=?4)",
            params![record.id, task, record.request, serde_json::to_string(record)?],
            |r| r.get::<_, bool>(0))?, "Reconcile delivery history before cleanup.");
        history.push(record);
    }
    ensure!(
        db.query_row(
            "SELECT count(*) FROM operation_receipts WHERE actor_key=?1
        AND operation_kind='pull_request_v5'",
            [task],
            |r| r.get::<_, usize>(0)
        )? == history.len(),
        "Restore the publication journal before cleanup."
    );
    let merged = match history.last() {
        None => false,
        Some(last)
            if history.iter().all(|record| {
                record.target == last.target
                    && record.generation == last.generation
                    && record.head == last.head
                    && record.registration == last.registration
                    && record.repo_id == last.repo_id
                    && record.repo_node == last.repo_node
                    && record.target_branch == last.target_branch
            }) && unpublished(&history)? =>
        {
            false
        }
        Some(r) if r.state == "closed" => false,
        Some(r) if r.state == "merged" && r.integration.is_some() => true,
        _ => bail!("Resolve the pull request and refresh delivery before cleanup."),
    };
    Ok((json_hash(&history)?, merged))
}

pub(crate) fn restore_history(db: &Connection, paths: &InstancePaths) -> Result<()> {
    ensure!(
        crate::workflow::start::restore_held(db)?,
        "Restore hold required."
    );
    for record in journal::entries(paths)? {
        write(db, &record)?;
    }
    Ok(())
}

pub(crate) fn release_integrated_claims(db: &Connection, paths: &InstancePaths) -> Result<()> {
    for record in journal::entries(paths)?
        .iter()
        .filter(|r| r.integration.is_some())
    {
        let changed = db.execute(
            "UPDATE claims SET state='complete',updated_at=?1
            WHERE task_id=?2 AND attempt_id=?3 AND state='running'
            AND EXISTS(SELECT 1 FROM restored_parked_claims WHERE claim_id=claims.id)",
            params![
                chrono::Utc::now().to_rfc3339(),
                record.target.task_id,
                record.target.attempt_id
            ],
        )?;
        ensure!(
            changed == 0
                || (changed == 1 && dependencies::recorded(db, &record.target.snapshot_id)?),
            "Keep the restored claim until the exact accepted merge is verified."
        );
    }
    Ok(())
}
