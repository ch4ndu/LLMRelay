use super::*;
use target::{integration, model::Checkpoint, wire::Scope};

const REVIEW: &str = "Check the accepted result and its original target branch.";

pub(super) fn scope(db: &Connection, task: &str) -> Result<Option<Scope>> {
    if !installed(db)? {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT t.project_id,t.version,r.attempt_id FROM tasks t
         JOIN target_operations r ON r.task_id=t.id AND r.action='record_integration' AND r.state='applied'
         WHERE t.id=?1 AND NOT EXISTS(SELECT 1 FROM operation_receipts pr
           WHERE pr.actor_key=t.id AND pr.operation_kind='pull_request_v5'
             AND json_extract(pr.result_json,'$.state')='merged')
         ORDER BY r.sequence DESC LIMIT 1",
        [task],
        |row| Ok(Scope {
            project_id: row.get(0)?,
            task_id: task.into(),
            task_version: row.get(1)?,
            attempt_id: row.get(2)?,
        }),
    ).optional()?)
}

pub(super) fn accepted(db: &Connection, snapshot: &str) -> Result<Option<integration::Recorded>> {
    let task: Option<String> = db
        .query_row(
            "SELECT a.task_id FROM snapshots s JOIN attempts a ON a.id=s.attempt_id
             WHERE s.id=?1 AND a.accepted_snapshot_id=s.id",
            [snapshot],
            |r| r.get(0),
        )
        .optional()?;
    let Some(task) = task else {
        return Ok(None);
    };
    let Some(scope) = scope(db, &task)? else {
        return Ok(None);
    };
    Ok(integration::verified_recording(db, &scope)?
        .filter(|record| record.point().source.accepted_snapshot_id.as_deref() == Some(snapshot)))
}

// A confirmed PR takes precedence for dependency credit. Its receipt does
// not erase the separately recorded local result from the desktop history.
pub(super) fn projected(db: &Connection, snapshot: &str) -> Result<Option<integration::Recorded>> {
    if !installed(db)? || crate::workflow::start::restore_held(db)? {
        return Ok(None);
    }
    let scope = db
        .query_row(
            "SELECT t.project_id,t.id,t.version,a.id FROM snapshots s
             JOIN attempts a ON a.id=s.attempt_id AND a.accepted_snapshot_id=s.id
             JOIN tasks t ON t.id=a.task_id
             WHERE s.id=?1 AND EXISTS(SELECT 1 FROM target_operations r
               WHERE r.task_id=t.id AND r.attempt_id=a.id
                 AND r.action='record_integration' AND r.state='applied')",
            [snapshot],
            |row| {
                Ok(Scope {
                    project_id: row.get(0)?,
                    task_id: row.get(1)?,
                    task_version: row.get(2)?,
                    attempt_id: Some(row.get(3)?),
                })
            },
        )
        .optional()?;
    let Some(scope) = scope else {
        return Ok(None);
    };
    Ok(integration::recorded(db, &scope)?
        .filter(|record| record.point().source.accepted_snapshot_id.as_deref() == Some(snapshot)))
}

pub(super) fn verify(
    db: &Connection,
    repo: &RepositoryInfo,
    point: &Checkpoint,
    proof: &merge::Integration,
    base: Option<&str>,
) -> Result<()> {
    let source = &point.source;
    ensure!(
        !crate::workflow::start::restore_held(db)?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
             WHERE t.id=?1 AND p.repository_identity=?2 AND p.repository_path=?3)",
                params![source.task_id, repo.identity, repo.root.to_str()],
                |r| r.get::<_, bool>(0),
            )?,
        REVIEW
    );
    let selected = workspace::reservation::input(db, &source.task_id)?;
    integration::verify_effects(repo, point, proof, selected.as_ref(), base)
}
