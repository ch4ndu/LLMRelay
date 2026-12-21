use crate::domain::{DecisionOwner, RunControlSettings, RunControls, RunStopReason};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, Transaction};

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
                (SELECT count(*) FROM claims WHERE repository_identity=p.repository_identity
                   AND state IN ('reserved','launching','running','unknown','stopping'))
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
    (controls.active_tasks >= controls.settings.concurrency_limit)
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
