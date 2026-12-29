use super::{
    delivery, evidence, journal, observe, reservation, source_registration, Application, Remote,
};
use crate::{
    config::InstancePaths,
    delivery::target::materialize::Request,
    store::{json_hash, Store},
    workspace::setup,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};

const REVIEW: &str =
    "The GitHub repository or branches changed. Keep both copies and review the replacement.";
const BLOCKED: &str =
    "Check GitHub access, both branches and pending delivery on the Mac. Then choose Check and retry workspace setup.";

// The replacement itself occupies the repository. Its parked source cannot
// make a new decision, and this read must never authorize publication.
pub(super) fn recovery_project(db: &Connection, request: &Request<'_>) -> Result<String> {
    let (project, repository): (String, String) = db.query_row(
        "WITH related AS (SELECT a.id FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN projects pr ON pr.id=t.project_id JOIN workspaces w ON w.repository_identity=pr.repository_identity
             WHERE w.id=?5 AND w.attempt_id=?2)
         SELECT t.project_id,c.repository_identity FROM tasks t JOIN occupied_claims c ON c.task_id=t.id
         JOIN target_links l ON l.successor_task_id=t.id AND l.consumed_attempt_id=c.attempt_id AND l.disposition='consumed'
         JOIN parked_claims p ON p.task_id=l.source_task_id AND p.attempt_id=?4
         WHERE t.id=?1 AND c.attempt_id=?2 AND c.state='unknown' AND l.link_id=?3
           AND c.attempt_id IN related AND p.attempt_id IN related
           AND c.repository_identity=(SELECT repository_identity FROM workspaces WHERE id=?5)
           AND NOT EXISTS(SELECT 1 FROM occupied_claims other
               WHERE other.repository_identity=c.repository_identity AND other.id!=c.id)
           AND NOT EXISTS(SELECT 1 FROM trip_setup_operations s JOIN projects pr ON pr.id=s.project_id
               WHERE pr.repository_identity=c.repository_identity AND s.state IN ('applying','recovery_required'))
           AND NOT EXISTS(SELECT 1 FROM blocked_checkout_actors WHERE attempt_id IN related)
           AND NOT EXISTS(SELECT 1 FROM cmux_task_workspaces m JOIN tasks other ON other.id=m.task_id
               JOIN projects pr ON pr.id=other.project_id WHERE pr.repository_identity=c.repository_identity
                 AND m.state IN ('opening','open','unknown'))
           AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id IN related
               AND status IN ('launch_reserved','running','launch_ambiguous','recovery_required'))
           AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id IN related AND state='issued')
           AND NOT EXISTS(SELECT 1 FROM permission_requests WHERE attempt_id IN related
               AND (state='pending' OR delivery_state IN ('reserved','unknown')))
           AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id IN related
               AND state IN ('reserved','capturing','recovery_required'))
           AND NOT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
               WHERE g.attempt_id IN related AND s.status NOT IN ('exited','launch_failed'))
           AND NOT EXISTS(SELECT 1 FROM chat_project_leases WHERE repository_identity=c.repository_identity)
           AND NOT EXISTS(SELECT 1 FROM chats WHERE repository_identity=c.repository_identity AND state!='closed')",
        params![
            request.task_id,
            request.attempt_id,
            request.link_id,
            request.point.source.attempt_id,
            request.workspace_id
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .context(BLOCKED)?;
    delivery::target::settlement::require_settled(db, Some(&repository)).context(BLOCKED)?;
    Ok(project)
}

fn registered(
    db: &Connection,
    paths: &InstancePaths,
    request: &Request<'_>,
) -> Result<delivery::RepositoryChoices> {
    let point = request.point;
    let source = &point.source;
    ensure!(
        db.is_autocommit()
            && db.path().map(std::path::Path::new) == Some(paths.database.as_path())
            && !paths.root.join("delivery").try_exists()?,
        BLOCKED
    );
    let project = recovery_project(db, request)?;
    Application::require_mobile_settled(db, Some(&source.task_id))?;
    setup::require_pinned_ready(db, &source.attempt_id)?;
    setup::require_pinned_ready(db, request.attempt_id)?;
    let registration = source_registration(db, &project, point)?;
    evidence::history(
        db,
        &journal::entries(paths)?,
        &project,
        point,
        &registration.repo.identity,
    )?;
    Ok(registration)
}

pub(crate) fn replacement(
    reader: &Store,
    paths: &InstancePaths,
    request: &Request<'_>,
    live: &dyn Fn() -> bool,
) -> Result<Remote> {
    let point = request.point;
    ensure!(point.target.remote.is_some(), REVIEW);
    ensure!(live(), BLOCKED);
    let (before, input, policy) = {
        let db = reader.lock()?;
        let before = registered(&db, paths, request)?;
        let input = reservation::input(&db, &point.source.task_id)?;
        ensure!(
            input.as_ref().map(json_hash).transpose()? == point.selected_input_hash,
            REVIEW
        );
        let policy = reservation::commit_key(&db, &point.source.task_id)?;
        (before, input, policy)
    };
    let start = input.as_ref().map_or(&point.source.base, |i| &i.parent);
    let observed = observe(paths, &before, point, start, &policy, live).context(BLOCKED)?;
    ensure!(live(), BLOCKED);
    let after = registered(&*reader.lock()?, paths, request)?;
    ensure!(
        before.settings == after.settings && before.config_hash == after.config_hash && live(),
        REVIEW
    );
    Ok(observed)
}
