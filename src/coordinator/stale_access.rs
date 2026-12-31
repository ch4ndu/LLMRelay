use crate::provider_compatibility::BundleSet;
use crate::workflow::task_access::{self, PauseEvidence};
use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

const ELIGIBLE: &str = "g.state='active' AND a.status='running' AND t.archived_at IS NULL
    AND t.attention NOT IN ('paused','pause_requested','needs_recovery','restart_parked','resume_failed')
    AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id
      AND c.kind IN ('pause_now','pause_after_role','cancel')
      AND c.state NOT IN ('rejected','finished','cancelled','superseded'))";

#[derive(PartialEq)]
struct Target {
    grant: String,
    task: String,
    version: i64,
    binding: String,
    evidence: PauseEvidence,
}

fn target(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<Option<Target>> {
    if crate::workflow::end::blocks_attempt(db, attempt)?
        || crate::delivery::round::unfinished(db, attempt)?
    {
        return Ok(None);
    }
    let evidence = task_access::pause_evidence(db, bundles, attempt)?;
    let unbound = matches!(
        evidence,
        PauseEvidence::MissingBinding | PauseEvidence::InvalidPlan
    );
    let sql = format!(
        "SELECT g.id,t.id,t.version,json_array(
            g.ready_version,g.reserved_attempt,g.folder,g.scope_hash,g.created_at,
            t.lifecycle,t.attention,
            CASE WHEN ?2 THEN json_array(t.title,t.description,t.acceptance_criteria_json,
                p.settings_json,w.policy_json,q.review_json) END,
            a.phase,a.context_id,a.base_revision,a.configuration_revision,a.setup_operation_id,
            a.parent_attempt_id,a.scope_hash,a.configuration_hash,a.updated_at,
            p.id,p.repository_identity,p.repository_path,p.base_revision,
            pb.version,pb.branch,pb.checkout_json,b.branch,b.selected_tip,
            w.id,w.path,w.repository_identity,w.base_revision,w.worktree_head,w.state,
            q.branch,q.reviewed_base,q.reserved_base,q.explicit_review,
            o.task_id,o.workspace_id,o.parent,o.branch,o.head,o.generation,o.state)
         FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
         JOIN task_access_grants g ON g.attempt_id=a.id AND g.task_id=t.id
         LEFT JOIN workspaces w ON w.attempt_id=a.id
         LEFT JOIN task_workspace_plans q ON q.task_id=t.id
         LEFT JOIN project_starting_branches pb ON pb.project_id=p.id
         LEFT JOIN task_starting_branches b ON b.task_id=t.id
         LEFT JOIN task_branch_owners o ON o.attempt_id=a.id
         WHERE a.id=?1 AND {ELIGIBLE}"
    );
    let row: Option<(String, String, i64, String)> = db
        .query_row(&sql, params![attempt, unbound], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let (grant, task, version, binding) = row.ok_or(AccessChanged)?;
    Ok(Some(Target {
        grant,
        task,
        version,
        binding,
        evidence,
    }))
}

#[derive(Debug, thiserror::Error)]
#[error("Task access changed during inspection. Check again on the next coordinator tick.")]
struct AccessChanged;

fn active_grants(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut query = db.prepare(&format!(
        "SELECT g.id,a.id FROM task_access_grants g
         JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
         WHERE {ELIGIBLE} ORDER BY g.rowid"
    ))?;
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn pause_one_stale_task(store: &crate::store::Store) -> Result<Option<Value>> {
    let mut connection = store.admission_connection()?;
    let read = connection.transaction()?;
    let version = |db: &Connection| db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version(&read)?;
    let active = active_grants(&read)?;
    let mut inspected = Vec::with_capacity(active.len());
    for (_, attempt) in &active {
        let Some(candidate) = target(&read, &store.compatibility_bundles, attempt)? else {
            inspected.push(None);
            continue;
        };
        if matches!(candidate.evidence, PauseEvidence::InvalidPlan)
            || !task_access::can_advance_in(&read, &store.compatibility_bundles, attempt)?
        {
            read.commit()?;
            return request(
                &mut connection,
                &store.compatibility_bundles,
                attempt,
                candidate,
            );
        }
        inspected.push(Some(candidate));
    }
    read.commit()?;
    // Session output can change data_version during Git inspection. Compare
    // only the inspected grants and their database bindings on a fresh reader.
    if before != version(&connection)? {
        let current = connection.transaction()?;
        if active_grants(&current)? != active {
            return Err(AccessChanged.into());
        }
        for ((_, attempt), observed) in active.iter().zip(inspected) {
            if target(&current, &store.compatibility_bundles, attempt)? != observed {
                return Err(AccessChanged.into());
            }
        }
    }
    Ok(None)
}

fn request(
    db: &mut Connection,
    bundles: &BundleSet,
    attempt: &str,
    observed: Target,
) -> Result<Option<Value>> {
    let mode = match observed.evidence {
        PauseEvidence::MissingBinding
        | PauseEvidence::InvalidPlan
        | PauseEvidence::InvalidScope { .. } => TransactionBehavior::Immediate,
        PauseEvidence::RequiresInspection { .. } => TransactionBehavior::Deferred,
    };
    let tx = db.transaction_with_behavior(mode)?;
    if target(&tx, bundles, attempt)?.as_ref() != Some(&observed) {
        return Err(AccessChanged.into());
    }
    if matches!(observed.evidence, PauseEvidence::RequiresInspection { .. })
        && task_access::can_advance_in(&tx, bundles, attempt)?
    {
        return Err(AccessChanged.into());
    }
    let op = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    if !task_access::request_pause_in(&tx, attempt, &op, &now)? {
        return Err(AccessChanged.into());
    }
    if tx.execute(
        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3",
        params![now, observed.task, observed.version],
    )? != 1
    {
        return Err(AccessChanged.into());
    }
    tx.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','task_access.scope_changed','attempt',?3,?4,?5)",
        params![uuid::Uuid::new_v4().to_string(),op,attempt,
            json!({"grant_id":observed.grant,"task_id":observed.task}).to_string(),now],
    )?;
    tx.commit()?;
    let mut result = json!({"action":"task_access_pause_requested","attempt_id":attempt});
    if matches!(observed.evidence, PauseEvidence::InvalidPlan) {
        result["reason"] = json!("Review this task's workspace and selected files again.");
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::DURING_GRANT;
    use crate::coordinator::{process_one_control, running_attempt_store, ControlWaits};
    use crate::operations::Application;
    use crate::store::Store;
    use crate::workspace::{branch, reservation};
    use std::path::PathBuf;

    fn active_grant() -> Result<(PathBuf, Store)> {
        let (root, _, store) = running_attempt_store("pause-grant");
        let repo =
            crate::server::web_operation_tests::server_test_repository(&root.canonicalize()?, 1);
        let mut db = store.admission_connection()?;
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE projects SET repository_identity=?1,repository_path=?2,base_revision=?3 WHERE id='p'",
            params![repo.identity, repo.root.to_str(), repo.head],
        )?;
        branch::register(&tx, "p", branch::registration_input(&repo)?)?;
        branch::record(&tx, "t", "main", &repo.head)?;
        assert_eq!(reservation::queue(&tx, "t")?.as_deref(), Some("main"));
        reservation::reserve(&tx, "t", &repo.head)?;
        tx.execute(
            "UPDATE attempts SET base_revision=?1 WHERE id='a'",
            [&repo.head],
        )?;
        tx.execute(
            "INSERT INTO workspaces(id,attempt_id,repository_identity,path,base_revision,worktree_head,
                policy_json,state,created_at,updated_at)
             VALUES('w','a',?1,?2,?3,?3,'{}','ready','now','now')",
            params![repo.identity, root.join("workspace").to_str(), repo.head],
        )?;
        let scope = task_access::check_fixture_scope(&tx, "t", 1)?;
        tx.execute(
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
                folder,scope_hash,state,created_at)
             SELECT 'grant','t',1,'a','a',path,?1,'active','now' FROM workspaces WHERE id='w'",
            [scope],
        )?;
        tx.execute(
            "INSERT INTO tasks(id,project_id,title,lifecycle,created_at,updated_at)
             VALUES('b','p','Other','backlog','now','now')",
            [],
        )?;
        tx.commit()?;
        assert_eq!(
            task_access::grant_id_in(&db, "a")?.as_deref(),
            Some("grant")
        );
        Ok((root, store))
    }

    fn during_grant(store: &Store, sql: &'static str) -> Result<()> {
        let other = store.admission_connection()?;
        DURING_GRANT.set(Some(Box::new(move || {
            assert_eq!(other.execute(sql, []).unwrap(), 1);
        })));
        Ok(())
    }

    fn assert_no_request(db: &Connection) -> Result<()> {
        assert!(DURING_GRANT.take().is_none());
        assert!(db.query_row(
            "SELECT t.attention='none' AND a.status='running'
                AND NOT EXISTS(SELECT 1 FROM controls WHERE kind='pause_now')
                AND NOT EXISTS(SELECT 1 FROM audit_events WHERE event_code='task_access.scope_changed')
             FROM tasks t JOIN attempts a ON a.task_id=t.id WHERE a.id='a'",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    }

    #[test]
    fn valid_grant_allows_unrelated_commit_without_deferring_tick() -> Result<()> {
        let (root, store) = active_grant()?;
        let db = store.admission_connection()?;
        let other = store.admission_connection()?;
        DURING_GRANT.set(Some(Box::new(move || {
            other
                .execute("UPDATE tasks SET version=version+1 WHERE id='b'", [])
                .unwrap();
            DURING_GRANT.set(Some(Box::new(|| panic!("repeated Git inspection"))));
        })));
        let result = pause_one_stale_task(&store);
        assert!(DURING_GRANT.take().is_some());
        assert!(result?.is_none());
        assert_no_request(&db)?;
        assert_eq!(
            db.query_row("SELECT version FROM tasks WHERE id='b'", [], |r| {
                r.get::<_, i64>(0)
            })?,
            2
        );

        db.execute_batch(
            "UPDATE tasks SET lifecycle='in_progress' WHERE id='b';
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
                status,created_at,updated_at)
             VALUES('other','b','other','planning','base',1,'running','now','now');",
        )?;
        during_grant(
            &store,
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
                folder,scope_hash,state,created_at)
             VALUES('new','b',2,'other','other','missing','scope','active','now')",
        )?;
        let error = pause_one_stale_task(&store).unwrap_err();
        assert!(error.is::<AccessChanged>(), "{error:#}");
        assert_no_request(&db)?;
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn damaged_plan_pauses_only_its_task_and_defers_after_repair() -> Result<()> {
        let (root, store) = active_grant()?;
        let mut db = store.admission_connection()?;
        let original: String = db.query_row(
            "SELECT review_json FROM task_workspace_plans WHERE task_id='t'",
            [],
            |r| r.get(0),
        )?;
        let update = "UPDATE task_workspace_plans SET review_json=?1 WHERE task_id='t'";
        db.execute(update, ["{}"])?;
        let damaged = target(&db, &store.compatibility_bundles, "a")?.unwrap();
        assert!(matches!(damaged.evidence, PauseEvidence::InvalidPlan));
        assert!(task_access::grant_id_in(&db, "a")?.is_none());
        db.execute(update, [original])?;
        assert!(request(&mut db, &store.compatibility_bundles, "a", damaged)
            .unwrap_err()
            .is::<AccessChanged>());
        assert_no_request(&db)?;
        db.execute(update, ["{}"])?;
        db.execute_batch(
            "UPDATE tasks SET version=version+1,lifecycle='in_progress' WHERE id='b';
             INSERT INTO attempts(id,task_id,context_id,phase,base_revision,configuration_revision,
                status,created_at,updated_at)
             VALUES('other','b','other','planning','base',1,'running','now','now');",
        )?;
        assert_eq!(pause_one_stale_task(&store)?.unwrap()["attempt_id"], "a");
        assert!(pause_one_stale_task(&store)?.is_none());
        assert!(!task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);
        assert!(task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "other"
        )?);
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn stale_scope_allows_unrelated_commit_then_requests_and_applies_once() -> Result<()> {
        let (root, store) = active_grant()?;
        let db = store.admission_connection()?;
        db.execute("UPDATE tasks SET title='Changed' WHERE id='t'", [])?;
        assert!(!task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);
        during_grant(&store, "UPDATE tasks SET version=version+1 WHERE id='b'")?;
        let result = pause_one_stale_task(&store)?.unwrap();
        assert_eq!(result["action"], "task_access_pause_requested");
        assert!(pause_one_stale_task(&store)?.is_none());
        assert!(db.query_row(
            "SELECT count(*)=1 FROM controls c JOIN audit_events e ON e.operation_id=c.requested_operation_id
             JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE c.kind='pause_now' AND c.state='requested' AND c.expected_version=1
               AND a.id='a' AND a.status='running' AND t.version=2 AND t.attention='pause_requested'
               AND e.event_code='task_access.scope_changed' AND e.entity_id='a'
               AND json_extract(e.detail_json,'$.grant_id')='grant'
               AND (SELECT version FROM tasks WHERE id='b')=2",
            [], |r| r.get::<_, bool>(0),
        )?);
        let paths = crate::config::InstancePaths::resolve(Some(root.clone()))?;
        paths.create()?;
        let app = Application::new(paths, store, std::env::current_exe()?)?;
        let applied = process_one_control(&app, true, &mut ControlWaits::default())?.unwrap();
        assert_eq!(applied["action"], "pause_now");
        assert!(db.query_row(
            "SELECT count(*)=1 FROM controls c JOIN audit_events e ON e.entity_id=c.id
             JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
             WHERE c.state='finished' AND e.event_code='control.applied' AND a.id='a'
               AND a.status='held' AND t.attention='paused' AND t.version=3",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        assert!(!task_access::can_advance_in(
            &db,
            &app.store.compatibility_bundles,
            "a"
        )?);
        assert!(pause_one_stale_task(&app.store)?.is_none());
        drop(app);
        drop(db);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn stale_scope_defers_changed_target_replacement_repair_and_cancel() -> Result<()> {
        let (root, store) = active_grant()?;
        let db = store.admission_connection()?;
        db.execute("UPDATE tasks SET title='Changed' WHERE id='t'", [])?;
        let defer = |change| -> Result<()> {
            during_grant(&store, change)?;
            let error = pause_one_stale_task(&store).unwrap_err();
            assert!(error.is::<AccessChanged>(), "{error:#}");
            assert_no_request(&db)
        };
        defer("UPDATE tasks SET version=version+1 WHERE id='t'")?;
        defer("UPDATE task_access_grants SET id='replacement' WHERE id='grant'")?;
        defer("UPDATE tasks SET title='Task' WHERE id='t'")?;
        assert_eq!(
            task_access::grant_id_in(&db, "a")?.as_deref(),
            Some("replacement")
        );
        defer("UPDATE tasks SET title='Changed' WHERE id='t'")?;
        assert!(!task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);
        defer(
            "INSERT INTO controls(id,attempt_id,kind,state,expected_version,payload_json,created_at,updated_at)
             VALUES('cancel','a','cancel','requested',2,'{}','now','now')",
        )?;
        assert!(pause_one_stale_task(&store)?.is_none());
        assert!(!task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn stale_git_rechecks_repaired_source_and_defers_snapshot_conflict() -> Result<()> {
        let (root, store) = active_grant()?;
        let db = store.admission_connection()?;
        let attributes = root.join("fixture-repository/.git/info/attributes");
        std::fs::write(&attributes, "# changed local policy\n")?;
        let restore = attributes.clone();
        DURING_GRANT.set(Some(Box::new(move || {
            DURING_GRANT.set(Some(Box::new(move || {
                std::fs::remove_file(restore).unwrap();
            })));
        })));
        assert!(pause_one_stale_task(&store)
            .unwrap_err()
            .is::<AccessChanged>());
        assert_no_request(&db)?;
        assert!(task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);

        std::fs::write(attributes, "# changed local policy\n")?;
        let writer = store.clone();
        DURING_GRANT.set(Some(Box::new(move || {
            during_grant(&writer, "UPDATE tasks SET version=version+1 WHERE id='b'").unwrap();
        })));
        let error = pause_one_stale_task(&store).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code),
            Some(rusqlite::ErrorCode::DatabaseBusy)
        );
        assert_no_request(&db)?;
        assert!(!task_access::can_advance_in(
            &db,
            &store.compatibility_bundles,
            "a"
        )?);
        during_grant(&store, "UPDATE tasks SET version=version+1 WHERE id='b'")?;
        assert_eq!(pause_one_stale_task(&store)?.unwrap()["attempt_id"], "a");
        assert_eq!(
            db.query_row("SELECT version FROM tasks WHERE id='b'", [], |r| {
                r.get::<_, i64>(0)
            })?,
            3
        );
        drop(db);
        drop(store);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
