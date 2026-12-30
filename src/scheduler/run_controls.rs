use crate::domain::{DecisionOwner, RunControlSettings, RunControls, RunStopReason};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, Transaction};
use serde_json::{json, Value};

fn advance_capacity(tx: &Transaction<'_>, operation: &str, version: i64, limit: i64) -> Result<()> {
    ensure!(
        version > 0
            && version < i64::MAX
            && (1..=4).contains(&limit)
            && !operation.trim().is_empty()
            && operation.len() <= 128
            && !operation.chars().any(char::is_control),
        "Refresh capacity and choose a limit from 1 to 4."
    );
    ensure!(
        !crate::workflow::start::restore_held(tx)?,
        "Finish restore recovery first."
    );
    ensure!(
        tx.execute(
            "UPDATE task_capacity SET version=version+1 WHERE singleton=1 AND version=?1",
            [version]
        )? == 1,
        "Capacity changed. Refresh and review the limits."
    );
    tx.execute("UPDATE state_revision SET revision=revision+1", [])?;
    Ok(())
}

pub(crate) fn save_provider_capacity(
    tx: &Transaction<'_>,
    operation: &str,
    version: i64,
    provider: crate::domain::Provider,
    limit: i64,
    manager_limit: i64,
) -> Result<crate::domain::OperationResult> {
    ensure!(
        (0..limit).contains(&manager_limit),
        "Choose zero Managers for workers only, or leave at least one provider place for a worker."
    );
    advance_capacity(tx, operation, version, limit)?;
    let id = provider.to_string();
    ensure!(
        tx.execute(
            "UPDATE provider_capacity SET session_limit=?2,manager_limit=?3 WHERE provider=?1",
            params![id, limit, manager_limit]
        )? == 1,
        "Refresh the selected provider."
    );
    Ok(crate::domain::OperationResult {
        operation_id: operation.into(),
        entity_kind: "provider_capacity".into(),
        entity_id: id,
        version: Some(version + 1),
        state: "saved".into(),
        detail: json!({"provider":provider,"limit":limit,"manager_limit":manager_limit}),
    })
}

pub(crate) fn save_capacity(
    tx: &Transaction<'_>,
    operation: &str,
    version: i64,
    project: Option<&str>,
    limit: i64,
) -> Result<crate::domain::OperationResult> {
    advance_capacity(tx, operation, version, limit)?;
    if let Some(id) = project {
        ensure!(id != "global" && !id.trim().is_empty() && id.len() <= 256
            && tx.query_row("SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND internal_purpose IS NULL)",
                [id], |r|r.get::<_,bool>(0))?, "Refresh the selected project.");
        tx.execute(
            "INSERT INTO project_capacity(project_id,task_limit) VALUES(?1,?2)
            ON CONFLICT(project_id) DO UPDATE SET task_limit=excluded.task_limit",
            params![id, limit],
        )?;
    } else {
        tx.execute(
            "UPDATE task_capacity SET global_limit=?1 WHERE singleton=1",
            [limit],
        )?;
    }
    Ok(crate::domain::OperationResult {
        operation_id: operation.into(),
        entity_kind: "capacity".into(),
        entity_id: project.unwrap_or("global").into(),
        version: Some(version + 1),
        state: "saved".into(),
        detail: json!({"project_id":project,"limit":limit}),
    })
}

pub(crate) fn capacity(db: &Connection) -> Result<Value> {
    let (version, limit, active): (i64, i64, i64) = db.query_row(
        "SELECT version,global_limit,(SELECT count(*) FROM occupied_claims) FROM task_capacity",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let projects = db
        .prepare(
            "SELECT p.id,coalesce(pc.task_limit,2),count(c.id)
        FROM projects p LEFT JOIN project_capacity pc ON pc.project_id=p.id
        LEFT JOIN tasks t ON t.project_id=p.id LEFT JOIN occupied_claims c ON c.task_id=t.id
        WHERE p.internal_purpose IS NULL GROUP BY p.id ORDER BY p.id",
        )?
        .query_map([], |r| {
            Ok(json!({"project_id":r.get::<_,String>(0)?,
            "limit":r.get::<_,i64>(1)?,"active":r.get::<_,i64>(2)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let parked = db
        .prepare("SELECT task_id,attempt_id FROM parked_claims ORDER BY task_id")?
        .query_map([], |r| {
            Ok(json!({"task_id":r.get::<_,String>(0)?,"attempt_id":r.get::<_,String>(1)?}))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut providers = Vec::new();
    for provider in ["codex", "claude", "agy"] {
        let counts = crate::store::session_counts(db, provider, None, None)?;
        providers.push(
            json!({"provider":provider,"limit":counts.limit,"manager_limit":counts.manager_limit,
            "active":counts.active,"managers":counts.managers}),
        );
    }
    Ok(
        json!({"version":version,"global_limit":limit,"active":active,"maximum":4,
        "projects":projects,"parked":parked,"providers":providers}),
    )
}

pub(crate) fn refresh_places(store: &crate::store::Store) -> Result<()> {
    let mut db = store.lock()?;
    let tx = db.transaction()?;
    if !crate::workflow::start::restore_held(&tx)? {
        settle_places(&tx)?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn settle_places(db: &Connection) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "Task settlement requires an admission transaction."
    );
    let candidates = db
        .prepare(
            "SELECT p.id,p.task_id,p.attempt_id,p.proof FROM parkable_claims p
        JOIN claims c ON c.id=p.id WHERE c.parked_generation IS NULL",
        )?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut verified = Vec::new();
    for (id, task, attempt, generation) in candidates {
        // Only the link transaction can establish the original place. A later
        // scheduler refresh must not repair lost evidence on an applied link.
        if crate::workspace::cleanup::replacement_protected(db, &task)?
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_parking_sources b
                 JOIN target_operations op ON op.operation_id=b.link_id AND op.state='pending'
                 WHERE b.task_id=?1 AND b.attempt_id=?2 AND b.disposition='held')",
                params![task, attempt],
                |row| row.get::<_, bool>(0),
            )?
        {
            continue;
        }
        if let Err(error) = crate::operations::require_schedule_member_effects_quiescent_in(
            db, &attempt,
        )
        .and_then(|()| crate::delivery::target::settlement::parking_evidence(db, &task, true))
        {
            if error.is::<rusqlite::Error>() {
                return Err(error);
            }
            continue;
        }
        verified.push((id, task, attempt, generation));
    }
    for (id, task, attempt, generation) in verified {
        db.execute(
            "UPDATE claims SET parked_generation=?2 WHERE id=?1 AND attempt_id=?3 AND task_id=?4
            AND parked_generation IS NULL AND state='running'",
            params![id, generation, attempt, task],
        )?;
    }
    Ok(())
}

// Only a recorded, owned separate worktree proves that its occupant accepts parallel work.
pub(super) const CLAIM_PERMITS_OVERLAP: &str = "(claim.state='running' AND EXISTS(
    SELECT 1 FROM workspaces w
    WHERE w.id=claim.separate_workspace AND w.attempt_id=claim.attempt_id
      AND w.repository_identity=claim.repository_identity AND w.state='ready'
      AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,
        '$.workspace_mode')='isolated_worktree'
      AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,
        '$.workspace_ownership')='owned_worktree'))";

const REPOSITORY_WAIT: &str = "Wait for Run alone or active repository work to finish.";

// The task_place_waits view still accepts an occupant in the project's own folder.
fn exclusive_occupant(db: &Connection, task: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
               JOIN occupied_claims claim ON claim.repository_identity=p.repository_identity
               WHERE t.id=?1 AND NOT {CLAIM_PERMITS_OVERLAP})
             AND NOT EXISTS(SELECT 1 FROM occupied_claims WHERE task_id=?1)"
        ),
        [task],
        |row| row.get(0),
    )?)
}

pub(crate) fn wait_reason(db: &Connection, task: &str) -> Result<Option<String>> {
    let recorded: Option<String> = db.query_row(
        "SELECT CASE WHEN EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
          JOIN delivery_holds h ON h.repository_identity=p.repository_identity OR h.repository_identity IS NULL
          WHERE t.id=?1) THEN 'Resolve the pending publication or merge first.'
        WHEN EXISTS(SELECT 1 FROM occupied_claims WHERE task_id=?1)
        THEN NULL ELSE reason END FROM task_place_waits WHERE task_id=?1",
        [task],
        |r| r.get(0),
    )?;
    if recorded.is_none() && exclusive_occupant(db, task)? {
        return Ok(Some(REPOSITORY_WAIT.into()));
    }
    Ok(recorded)
}

// A consumed replacement can itself be replaced. Every earlier source in
// that chain must still own its place, even when the current claim is new.
pub(crate) fn sources_parked(db: &Connection, task: &str) -> Result<bool> {
    if !crate::workflow::progression::installed(db)? {
        return Ok(false);
    }
    let mut sources = db.prepare(
        "SELECT parent.source_task_id,EXISTS(
           SELECT 1 FROM target_parking_sources b JOIN parked_claims pc
             ON pc.task_id=b.task_id AND pc.attempt_id=b.attempt_id
           WHERE b.link_id=parent.link_id),p.request_id IS NULL
         FROM target_links child JOIN target_links parent
         ON parent.root_task_id=child.root_task_id AND parent.disposition='consumed'
         LEFT JOIN target_proposals p ON p.proposal_id=parent.proposal_id
         WHERE child.successor_task_id=?1 AND child.disposition='consumed'",
    )?;
    let mut rows = sources.query([task])?;
    while let Some(row) = rows.next()? {
        if !row.get::<_, bool>(1)? {
            return Ok(false);
        }
        if row.get::<_, bool>(2)? {
            let source: String = row.get(0)?;
            if crate::delivery::target::settlement::parking_evidence(db, &source, false).is_err() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub(crate) fn reacquire(tx: &Transaction<'_>, attempt: &str) -> Result<()> {
    crate::delivery::require_local_write(tx, attempt)?;
    let task: String =
        tx.query_row("SELECT task_id FROM attempts WHERE id=?1", [attempt], |r| {
            r.get(0)
        })?;
    ensure!(
        sources_parked(tx, &task)?,
        "Check the original parked tasks."
    );
    if crate::workspace::cleanup::replacement_protected(tx, &task)? {
        crate::delivery::target::settlement::parking_evidence(tx, &task, false)?;
        // The readmission trigger additionally requires the exact pending
        // cancellation. A missing place must never turn into a successful no-op.
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM parked_claims pc JOIN target_parking_sources b
                 ON b.task_id=pc.task_id AND b.attempt_id=pc.attempt_id
                 JOIN target_operations op ON op.operation_id=b.link_id AND op.state='applied'
                 WHERE pc.task_id=?1 AND pc.attempt_id=?2 AND b.disposition='held'
                   AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='target_source_readmission'))",
                params![task, attempt],
                |r| r.get::<_, bool>(0),
            )?,
            "Check the parked source before cancelling the replacement."
        );
    }
    let parked: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM parked_claims WHERE attempt_id=?1 AND task_id=?2)",
        params![attempt, task],
        |row| row.get(0),
    )?;
    ensure!(!parked || !exclusive_occupant(tx, &task)?, REPOSITORY_WAIT);
    tx.execute(
        "UPDATE claims SET parked_generation=NULL WHERE attempt_id=?1 AND task_id=?2
        AND state='running' AND parked_generation IS NOT NULL",
        params![attempt, task],
    )?;
    Ok(())
}

/// Diagnostics can open a schema-1 workspace before its first writable
/// startup. Empty connection-local views project controls as off without
/// upgrading the file or hiding a damaged, partially installed extension.
pub(crate) fn prepare_readonly(db: &Connection) -> rusqlite::Result<()> {
    let missing: bool = db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM main.sqlite_schema
            WHERE name IN ('project_run_controls','automatic_task_starts'))",
        [],
        |row| row.get(0),
    )?;
    if missing {
        db.execute_batch(
            "CREATE TEMP VIEW project_run_controls(project_id,started_at,paused,start_limit,
                 failure_limit,concurrency_limit,hold_checks,consecutive_failures)
                 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
             CREATE TEMP VIEW automatic_task_starts(project_id) AS SELECT NULL WHERE 0;",
        )?;
    }
    Ok(())
}

pub(crate) fn load(db: &Connection, project: &str) -> rusqlite::Result<RunControls> {
    db.prepare_cached(
        "SELECT c.project_id IS NOT NULL,c.started_at,c.paused,c.start_limit,c.failure_limit,
                c.concurrency_limit,c.hold_checks,c.consecutive_failures,
                (SELECT count(*) FROM automatic_task_starts WHERE project_id=p.id),
                (SELECT count(*) FROM occupied_claims claim JOIN tasks t ON t.id=claim.task_id
                   WHERE t.project_id=p.id)
           FROM projects p LEFT JOIN project_run_controls c ON c.project_id=p.id
          WHERE p.id=?1",
    )?
    .query_row([project], |row| {
        let active_tasks = row.get(9)?;
        if !row.get::<_, bool>(0)? {
            return Ok(RunControls {
                active_tasks,
                ..RunControls::default()
            });
        }
        let started_at: Option<String> = row.get(1)?;
        let settings = RunControlSettings {
            enabled: started_at.is_some(),
            paused: row.get(2)?,
            start_limit: row.get(3)?,
            failure_limit: row.get(4)?,
            concurrency_limit: row.get(5)?,
            hold_checks: row.get(6)?,
        };
        let consecutive_failures = row.get(7)?;
        let starts = row.get(8)?;
        let stop_reason = if !settings.enabled {
            None
        } else if settings.paused {
            Some(RunStopReason::Paused)
        } else if consecutive_failures >= settings.failure_limit {
            Some(RunStopReason::FailureLimit)
        } else if starts >= settings.start_limit {
            Some(RunStopReason::StartLimit)
        } else {
            None
        };
        Ok(RunControls {
            settings,
            started_at,
            starts,
            consecutive_failures,
            active_tasks,
            stop_reason,
        })
    })
}

pub(crate) fn update(
    tx: &Transaction<'_>,
    project: &str,
    version: i64,
    settings: &RunControlSettings,
    reset: bool,
    now: &str,
) -> Result<RunControls> {
    ensure!(
        (1..=100).contains(&settings.start_limit)
            && (1..=20).contains(&settings.failure_limit)
            && (1..=2).contains(&settings.concurrency_limit),
        "Choose 1 to 100 starts, 1 to 20 consecutive failures and 1 or 2 concurrent tasks."
    );
    ensure!(
        settings.enabled || !(settings.paused || settings.hold_checks || reset),
        "Turn on run controls to pause starts, hold checks or reset the counts."
    );
    let changed = tx.execute(
        "UPDATE projects SET version=version+1,updated_at=?1
         WHERE id=?2 AND version=?3 AND internal_purpose IS NULL",
        params![now, project, version],
    )?;
    ensure!(
        changed == 1,
        "The project changed. Refresh the queue and try again."
    );
    // One-time permission is consumed on reservation. Avoid cancelling a
    // check in the short gap between that commit and its actual launch.
    if settings.hold_checks {
        let starting: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM check_runs r JOIN attempts a ON a.id=r.attempt_id
                JOIN tasks t ON t.id=a.task_id WHERE t.project_id=?1
                AND r.status='launch_reserved' AND r.launch_state='reserved')",
            [project],
            |row| row.get(0),
        )?;
        ensure!(
            !starting,
            "A check is starting. Apply the hold again after it starts or finishes."
        );
    }
    if reset || !settings.enabled {
        tx.execute(
            "DELETE FROM automatic_task_starts WHERE project_id=?1",
            [project],
        )?;
    }
    tx.execute(
        "INSERT INTO project_run_controls(project_id,started_at,paused,start_limit,
                 failure_limit,concurrency_limit,hold_checks) VALUES(?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(project_id) DO UPDATE SET
            started_at=CASE WHEN ?8 THEN excluded.started_at ELSE coalesce(started_at,excluded.started_at) END,
            consecutive_failures=CASE WHEN ?8 THEN 0 ELSE consecutive_failures END,
            paused=excluded.paused,start_limit=excluded.start_limit,failure_limit=excluded.failure_limit,
            concurrency_limit=excluded.concurrency_limit,hold_checks=excluded.hold_checks",
        params![
            project, settings.enabled.then_some(now), settings.paused, settings.start_limit,
            settings.failure_limit, settings.concurrency_limit, settings.hold_checks,
            reset || !settings.enabled
        ],
    )?;
    Ok(load(tx, project)?)
}

pub(super) fn hold(
    controls: &RunControls,
    automatic: bool,
) -> Option<(&'static str, DecisionOwner)> {
    if automatic {
        if let Some(reason) = controls.stop_reason {
            let code = match reason {
                RunStopReason::Paused => "scheduler.run_paused",
                RunStopReason::FailureLimit => "scheduler.failure_limit",
                RunStopReason::StartLimit => "scheduler.start_limit",
            };
            return Some((code, DecisionOwner::Human));
        }
    }
    (automatic && controls.active_tasks >= controls.settings.concurrency_limit)
        .then_some(("scheduler.project_capacity_full", DecisionOwner::Service))
}

#[derive(Debug, thiserror::Error)]
#[error("Checks are on hold for this project. Release the hold in the queue to allow new checks.")]
pub(crate) struct ChecksHeld;

pub(crate) fn checks_held(db: &Connection, attempt: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN tasks t ON t.id=a.task_id
           JOIN project_run_controls c ON c.project_id=t.project_id
           WHERE a.id=?1 AND c.started_at IS NOT NULL AND c.hold_checks=1)",
        [attempt],
        |row| row.get(0),
    )
}
