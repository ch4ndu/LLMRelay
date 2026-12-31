use super::{
    checkout_identity, inspect_for_registration, read_only_git_command, reservation, setup,
    RepositoryInfo,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const PREFIX: &str = "agentpane/task-";
const MISSING: &str = "Choose an existing, unambiguous local starting branch in Workspace setup.";

pub(crate) fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !matches!(
            name.to_ascii_uppercase().as_str(),
            "HEAD"
                | "FETCH_HEAD"
                | "ORIG_HEAD"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "REVERT_HEAD"
                | "AUTO_MERGE"
        )
        && !(matches!(name.len(), 40 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit()))
        && !name.to_ascii_lowercase().starts_with(PREFIX)
        && !name.to_ascii_lowercase().starts_with("refs/")
        && !name.contains("..")
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.to_ascii_lowercase().ends_with(".lock")
        })
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "-._/".contains(c))
        && setup::safe_label(name)
}

pub(crate) fn task_name(task: &str) -> String {
    format!("{PREFIX}{}", &reservation::digest(task.as_bytes())[..20])
}

const REF_FIELDS: &str = "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)";

fn folded_name(name: &str) -> String {
    name.to_uppercase().to_lowercase()
}

pub(super) fn local(repo: &RepositoryInfo) -> Result<BTreeMap<String, String>> {
    Ok(local_inventory(repo)?.0)
}

/// Also reports whether any local branch, including an app task branch, was left out.
pub(super) fn local_inventory(repo: &RepositoryInfo) -> Result<(BTreeMap<String, String>, bool)> {
    let bytes = reservation::bounded_output(
        read_only_git_command(&repo.root)?.args([
            "for-each-ref",
            "--sort=refname",
            "--count=4097",
            REF_FIELDS,
            "refs/heads/",
        ]),
        2 * 1024 * 1024,
    )?;
    let refs = std::str::from_utf8(&bytes).context("Check local branch names for invalid text.")?;
    let mut seen = BTreeSet::new();
    let mut choices = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    let mut omitted = false;
    for (index, row) in refs.lines().enumerate() {
        ensure!(
            index < 4096,
            "Too many local branches to verify safely. Reduce the local branch list."
        );
        let mut fields = row.split('\0');
        let name = fields
            .next()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .context(MISSING)?;
        let folded = folded_name(name);
        if !seen.insert(folded.clone()) {
            ambiguous.insert(folded);
        }
        let oid = fields.next().context(MISSING)?;
        if valid(name)
            && matches!(oid.len(), 40 | 64)
            && oid.bytes().all(|b| b.is_ascii_hexdigit())
            && fields.next() == Some("commit")
            && fields.next() == Some("")
            && fields.next().is_none()
        {
            choices.insert(name.to_owned(), oid.to_owned());
        } else {
            omitted = true;
        }
    }
    choices.retain(|key, _| !ambiguous.contains(&folded_name(key)));
    Ok((choices, omitted || !ambiguous.is_empty()))
}

fn exact_head(root: &Path, name: &str, reason: &'static str) -> Result<Option<String>> {
    let reference = format!("refs/heads/{name}");
    let folded = folded_name(name);
    let descendant = format!("{folded}/");
    // Git's case matching misses Unicode aliases in both leaf and directory names.
    let mut command = read_only_git_command(root)?;
    command.args([
        "for-each-ref",
        "--ignore-case",
        "--count=4098",
        REF_FIELDS,
        &reference,
        "refs/heads/**/*[! -~]*",
        "refs/heads/**/*[! -~]*/**",
    ]);
    if !name.is_ascii() && folded.is_ascii() {
        command.arg(format!("refs/heads/{folded}"));
    }
    let bytes = reservation::bounded_output(&mut command, 2 * 1024 * 1024)?;
    let refs = std::str::from_utf8(&bytes)?;
    ensure!(refs.is_empty() || refs.ends_with('\n'), reason);
    let mut tip = None;
    for (index, row) in refs.lines().enumerate() {
        // Allow the full picker inventory plus the newly created task ref.
        ensure!(index < 4097, reason);
        let mut fields = row.split('\0');
        let candidate = fields
            .next()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .context(reason)?;
        let key = folded_name(candidate);
        if key != folded {
            ensure!(!key.starts_with(&descendant), reason);
            continue;
        }
        let oid = fields.next().context(reason)?;
        ensure!(
            candidate == name
                && tip.is_none()
                && matches!(oid.len(), 40 | 64)
                && oid.bytes().all(|b| b.is_ascii_hexdigit())
                && fields.next() == Some("commit")
                && fields.next() == Some("")
                && fields.next().is_none(),
            reason
        );
        tip = Some(oid.to_owned());
    }
    Ok(tip)
}

fn saved_tip(repo: &RepositoryInfo, name: &str) -> Result<String> {
    ensure!(valid(name), MISSING);
    exact_head(&repo.root, name, MISSING)?.context(MISSING)
}

pub(super) fn tip(repo: &RepositoryInfo, name: &str) -> Result<String> {
    ensure!(valid(name), MISSING);
    local(repo)?.remove(name).context(MISSING)
}

#[derive(Debug, thiserror::Error)]
#[error("The intended task branch is already in use. Keep the existing work and create a separate draft.")]
pub(crate) struct TaskBranchOccupied;

pub(super) fn vacant(repo: &RepositoryInfo, task: &str) -> Result<()> {
    let name = task_name(task);
    ensure!(
        task_tip(&repo.root, &repo.common_directory, &name)?
            .0
            .is_none()
            && owners(&repo.root, &repo.common_directory, &name)? == 0,
        TaskBranchOccupied
    );
    Ok(())
}

const FRESH_HOLD: &str =
    "Keep the existing task copy. Review its branch and delivery history or create a separate draft.";

fn fresh_binding(db: &Connection, parent: &str, claim: &str) -> Result<(String, String, String)> {
    crate::operations::require_schedule_member_effects_quiescent_in(db, parent)?;
    crate::delivery::require_local_write(db, parent)?;
    db.query_row(
        "SELECT o.task_id,o.head,c.id FROM task_branch_owners o
         JOIN attempts a ON a.id=o.attempt_id AND a.task_id=o.task_id
         JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=a.task_id AND c.repository_identity=w.repository_identity
         WHERE a.id=?1 AND o.state='owned' AND c.state=?2 AND w.state='ready'
           AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
           AND o.head=a.base_revision AND o.head=w.worktree_head AND o.head=w.base_revision
           AND a.human_acceptance_at IS NULL AND a.accepted_snapshot_id IS NULL AND a.candidate_hash IS NULL
           AND NOT EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM snapshots WHERE attempt_id=a.id AND kind='candidate')
           AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id AND state='issued')
           AND NOT EXISTS(SELECT 1 FROM claims other WHERE other.attempt_id=a.id AND other.id<>c.id)
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=o.task_id)
           AND NOT EXISTS(SELECT 1 FROM workspace_setup_runs WHERE workspace_id=w.id AND state='preparing')
           AND NOT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=a.id AND delivery_state='reserved')
           AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=o.task_id AND operation_kind='pull_request_v5')
           AND NOT EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=o.task_id AND state IN ('opening','open','unknown'))",
        params![parent,claim], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).context(FRESH_HOLD)
}

fn fresh_checks(db: &Connection, parent: &str, claim: &str) -> Result<()> {
    let (task, base, _) = fresh_binding(db, parent, claim)?;
    crate::workflow::end::cleanup_evidence(db, &task)?;
    super::cleanup::require_live(db, &task)?;
    if db
        .path()
        .is_some_and(|path| Path::new(path).ends_with("state/agentpane.sqlite3"))
    {
        crate::delivery::reconcile::cleanup_history(db, &super::cleanup::paths_for(db)?, &task)?;
    }
    reservation::require_source(db, &task, &base)?;
    require_fresh_tip(db, &task, &base)
}

fn require_fresh_tip(db: &Connection, task: &str, base: &str) -> Result<()> {
    let (repo, _) = reservation::project(db, task)?;
    ensure!(
        reservation::input(db, task)?.is_none()
            && selected(db, task, &repo, None, false)?.1 == base,
        FRESH_HOLD
    );
    Ok(())
}

pub(crate) fn require_fresh_plan(db: &Connection, attempt: &str) -> Result<()> {
    if let Some(owner) = prepare_acceptance(db, attempt)? {
        fresh_checks(db, attempt, "running")?;
        verify_fresh_origin(db, attempt, &owner)?;
    }
    Ok(())
}

fn verify_fresh_origin(db: &Connection, attempt: &str, owner: &Owner) -> Result<()> {
    setup::require_ready(db, attempt)?;
    if db
        .path()
        .is_some_and(|path| Path::new(path).ends_with("state/agentpane.sqlite3"))
    {
        crate::service::ownership::verify_task_origin(
            &super::cleanup::paths_for(db)?,
            &reservation::project(db, &owner.task)?.0,
            &owner.repo.root,
            &owner.proof,
        )?;
    }
    Ok(())
}

// The return remains part of history even when the retained copy can no longer be verified.
pub(crate) fn returned_parent(db: &Connection, task: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT a.id FROM tasks t JOIN attempts a ON a.task_id=t.id
         JOIN task_workflow_selections s ON s.task_id=t.id
         WHERE t.id=?1 AND t.archived_at IS NULL AND t.lifecycle IN ('backlog','ready')
           AND s.family='trip' AND s.workspace_mode='isolated_worktree'
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM attempts later WHERE later.task_id=t.id AND later.rowid>a.rowid)
           AND a.status='cancelled' AND EXISTS(SELECT 1 FROM trip_progression_decisions d
             WHERE d.task_id=t.id AND d.attempt_id=a.id AND d.action='fresh_plan' AND d.gate='planning')",
        [task], |r| r.get(0),
    ).optional()?)
}

pub(super) fn available(
    db: &Connection,
    repo: &RepositoryInfo,
    task: &str,
    head: &str,
) -> Result<()> {
    let Some(parent) = returned_parent(db, task)? else {
        ensure!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=?1 AND reserved_base IS NOT NULL)",
            [task], |r| r.get::<_,bool>(0),
        )?, FRESH_HOLD);
        return vacant(repo, task);
    };
    ensure!(!parent.trim().is_empty() && parent.len() <= 256 && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_branch_owners o JOIN attempts a ON a.id=o.attempt_id
         WHERE o.task_id=?1 AND o.attempt_id=?2 AND o.state='owned' AND o.head=?3
           AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=?1 AND status NOT IN ('cancelled','done','failed'))
           AND NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE parent=a.id OR (task_id=?1 AND state='reserved'))
           AND NOT EXISTS(SELECT 1 FROM claims WHERE task_id=?1 AND state IN ('reserved','launching','running','unknown','stopping'))
           AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=?1 AND state='active'))",
        params![task,parent,head], |r| r.get::<_,bool>(0),
    )?, FRESH_HOLD);
    verify_returned_copy(db, &parent)
}

fn verify_returned_copy(db: &Connection, parent: &str) -> Result<()> {
    fresh_checks(db, parent, "cancelled")?;
    let owner = prepare_acceptance(db, parent)?.context(FRESH_HOLD)?;
    verify_fresh_origin(db, parent, &owner)
}

pub(crate) fn before_materialization(db: &Connection, attempt: &str) -> Result<()> {
    crate::delivery::require_local_write(db, attempt)?;
    crate::delivery::target::materialize::activation::reserved(db, attempt)?;
    let fresh = fresh_parent(db, attempt)?;
    let row: Option<(String, String, String)> = db
        .query_row(
            "SELECT o.task_id,p.branch,p.reserved_base FROM task_branch_owners o
          JOIN task_workspace_plans p ON p.task_id=o.task_id
          WHERE o.attempt_id=?1 AND o.state='reserved' AND o.parent IS ?2",
            params![attempt, fresh],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    ensure!(fresh.is_none() || row.is_some(), FRESH_HOLD);
    if let Some((task, name, base)) = row {
        super::cleanup::require_live(db, &task)?;
        let (repo, _) = reservation::project(db, &task)?;
        let tip = saved_tip(&repo, &name)?;
        let current = if let Some(input) = reservation::input(db, &task)? {
            input.commit == base && input.parent == tip
        } else {
            super::is_ancestor(&repo, &base, &tip)?
        };
        ensure!(
            current && choice(db, &task)?.as_deref() == Some(name.as_str()),
            "The starting branch changed before the workspace could be prepared."
        );
        if let Some(parent) = fresh {
            verify_returned_copy(db, &parent)?;
        } else {
            vacant(&repo, &task)?;
        }
    }
    Ok(())
}

pub(crate) fn registration_input(repo: &RepositoryInfo) -> Result<(Option<&str>, String)> {
    let branch = repo
        .branch
        .as_deref()
        .filter(|b| valid(b))
        .filter(|b| tip(repo, b).ok().as_ref() == Some(&repo.head));
    Ok((branch, checkout_identity(repo)?.to_string()))
}

pub(crate) fn register(
    db: &Connection,
    id: &str,
    (branch, checkout): (Option<&str>, String),
) -> Result<()> {
    db.execute("INSERT INTO project_starting_branches(project_id,version,branch,checkout_json)
        VALUES(?1,?2,?3,?4) ON CONFLICT(project_id) DO UPDATE SET
        checkout_json=excluded.checkout_json,
        version=CASE WHEN project_starting_branches.branch IS NULL THEN 0 ELSE project_starting_branches.version+1 END",
        params![id, i64::from(branch.is_some()), branch, checkout])?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    project_id: String,
}

fn registration(
    db: &Connection,
    id: &str,
) -> Result<(i64, Option<String>, String, String, Option<String>)> {
    ensure!(!id.is_empty() && id.len() <= 256, "Choose a project.");
    Ok(db.query_row("SELECT coalesce(b.version,0),b.branch,p.repository_path,p.repository_identity,b.checkout_json
        FROM projects p LEFT JOIN project_starting_branches b ON b.project_id=p.id
        WHERE p.id=?1 AND p.internal_purpose IS NULL", [id],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?)
}

fn verified(path: &str, identity: &str, checkout: Option<&str>) -> Result<RepositoryInfo> {
    let repo = inspect_for_registration(Path::new(path))?;
    ensure!(
        matches_registration(&repo, path, identity, checkout),
        "The registered folder changed. Review Project settings."
    );
    Ok(repo)
}

pub(super) fn matches_registration(
    repo: &RepositoryInfo,
    path: &str,
    identity: &str,
    checkout: Option<&str>,
) -> bool {
    let pinned = |expected: &str| checkout_identity(repo).is_ok_and(|v| v.to_string() == expected);
    repo.root == Path::new(path) && repo.identity == identity && checkout.is_none_or(pinned)
}

pub(crate) fn list(store: &crate::store::Store, query: Query) -> Result<Value> {
    let reader = store.independent_reader()?;
    let db = reader.lock()?;
    let id = query.project_id;
    let (version, default, path, identity, checkout) = registration(&db, &id)?;
    let mut result = json!({"project_id":id,"version":version,"default_branch":default,
        "branches":[],"truncated":false,"reason":""});
    // Listing is local and read-only. A legacy project without a pinned checkout
    // still needs the full Chat ownership check before we inspect its branches.
    if checkout.is_none() {
        crate::chat::check_folders(store)?;
    }
    let choices = verified(&path, &identity, checkout.as_deref()).and_then(|repo| local(&repo));
    let Ok(choices) = choices else {
        result["reason"] = json!("Cannot verify the folder or local branch list. Check Project settings and the number of branches.");
        return Ok(result);
    };
    let truncated = choices.len() > 256;
    result["truncated"] = json!(truncated);
    result["reason"] = json!(match &default {
        Some(name) if !choices.contains_key(name) =>
            "The saved starting branch is unavailable. Choose another local branch.",
        _ if truncated => "Only the first 256 local branches are shown.",
        None => "Choose a default local starting branch.",
        _ => "",
    });
    result["branches"] = json!(choices.into_keys().take(256).collect::<Vec<_>>());
    Ok(result)
}

pub(crate) fn set(db: &Connection, id: &str, expected: i64, name: &str) -> Result<()> {
    let (version, _, path, identity, checkout) = registration(db, id)?;
    ensure!(
        expected == version && expected < i64::MAX,
        "Refresh the project starting branch."
    );
    let repo = verified(&path, &identity, checkout.as_deref())?;
    ensure!(local(&repo)?.keys().take(256).any(|n| n == name), MISSING);
    db.execute("INSERT INTO project_starting_branches(project_id,version,branch,checkout_json)
        VALUES(?1,?2,?3,?4) ON CONFLICT(project_id) DO UPDATE SET version=excluded.version,branch=excluded.branch",
        params![id,version+1,name,checkout_identity(&repo)?.to_string()])?;
    Ok(())
}

pub(crate) fn choice(db: &Connection, task: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT branch FROM task_starting_branches WHERE task_id=?1",
            [task],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

pub(crate) fn selected(
    db: &Connection,
    task: &str,
    repo: &RepositoryInfo,
    requested: Option<&str>,
    explicit: bool,
) -> Result<(String, String)> {
    let (branch, previous, checkout): (Option<String>, Option<String>, String) = db
        .query_row(
            "SELECT b.branch,b.selected_tip,pb.checkout_json
        FROM tasks t JOIN projects p ON p.id=t.project_id
        JOIN project_starting_branches pb ON pb.project_id=p.id
        LEFT JOIN task_starting_branches b ON b.task_id=t.id WHERE t.id=?1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .context("Review the project's starting branch in Project settings.")?;
    ensure!(
        checkout_identity(repo)?.to_string() == checkout,
        "The project folder changed. Review Project settings."
    );
    let name = requested.or(branch.as_deref()).context(MISSING)?;
    let head = if branch.as_deref() == Some(name) && previous.is_some() {
        saved_tip(repo, name)?
    } else {
        tip(repo, name)?
    };
    if !explicit {
        if let Some(before) = previous {
            ensure!(
                super::is_ancestor(repo, &before, &head)?,
                "The starting branch was rewritten. Review workspace setup."
            );
        }
    }
    Ok((name.to_owned(), head))
}

pub(crate) fn record(db: &Connection, task: &str, name: &str, oid: &str) -> Result<()> {
    db.execute("INSERT INTO task_starting_branches(task_id,branch,selected_tip) VALUES(?1,?2,?3)
        ON CONFLICT(task_id) DO UPDATE SET branch=excluded.branch, selected_tip=excluded.selected_tip",
        params![task,name,oid])?;
    Ok(())
}

pub(crate) fn draft_choice(
    db: &Connection,
    project: &str,
    requested: Option<&str>,
) -> Result<(String, String)> {
    let (_, default, path, identity, checkout) = registration(db, project)?;
    let name = requested.or(default.as_deref()).context(MISSING)?;
    ensure!(checkout.is_some(), MISSING);
    let repo = verified(&path, &identity, checkout.as_deref())?;
    Ok((name.to_owned(), tip(&repo, name)?))
}

pub(crate) fn bind(
    db: &Connection,
    task: &str,
    requested: Option<&str>,
    selected: Result<(String, String)>,
) -> Result<()> {
    if !reservation::ordinary(db, task)? {
        ensure!(
            requested.is_none(),
            "Original folder tasks use the current checkout."
        );
        return Ok(());
    }
    match selected {
        Ok((name, head)) => record(db, task, &name, &head),
        Err(_) if requested.is_none() => {
            db.execute(
                "UPDATE task_starting_branches SET branch=NULL WHERE task_id=?1",
                [task],
            )?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn save_recipe(
    db: &Connection,
    revision: &str,
    choice: Option<(String, String)>,
) -> Result<()> {
    let (name, oid) = choice.unzip();
    db.execute(
        "INSERT INTO recipe_starting_branches(revision_id,branch,selected_tip) VALUES(?1,?2,?3)",
        params![revision, name, oid],
    )?;
    Ok(())
}

pub(crate) fn use_recipe(db: &Connection, task: &str, revision: &str) -> Result<()> {
    db.execute("INSERT INTO task_starting_branches(task_id,branch,selected_tip)
        SELECT ?1,branch,selected_tip FROM recipe_starting_branches WHERE revision_id=?2
        ON CONFLICT(task_id) DO UPDATE SET branch=excluded.branch,selected_tip=excluded.selected_tip",
        params![task,revision])?;
    Ok(())
}

const CHANGED: &str =
    "Task branch ownership changed. Keep both workspaces and review the task before continuing.";

pub(crate) fn fresh_parent(db: &Connection, attempt: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT p.id FROM attempts a JOIN attempts p ON p.id=a.parent_attempt_id AND p.task_id=a.task_id
         JOIN task_branch_owners o ON o.attempt_id=p.id AND o.task_id=p.task_id
         WHERE a.id=?1 AND p.status='cancelled' AND p.base_revision=a.base_revision
           AND EXISTS(SELECT 1 FROM trip_progression_decisions d WHERE d.attempt_id=p.id
              AND d.task_id=p.task_id AND d.action='fresh_plan' AND d.gate='planning')
           AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=a.id)",
        [attempt], |r| r.get(0),
    ).optional()?)
}

pub(crate) fn verify_fresh_recovery(db: &Connection, attempt: &str) -> Result<()> {
    let Some(parent) = fresh_parent(db, attempt)? else {
        return Ok(());
    };
    let (task, base, state): (String, String, String) = db.query_row(
        "SELECT a.task_id,a.base_revision,o.state FROM attempts a
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=a.task_id
         WHERE a.id=?1 AND o.parent=?2 AND o.head=a.base_revision
           AND ?2=(SELECT id FROM attempts WHERE task_id=a.task_id AND rowid<a.rowid ORDER BY rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=a.task_id AND rowid>a.rowid)",
        params![attempt,parent], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    ).context(FRESH_HOLD)?;
    if state == "reserved" {
        return fresh_checks(db, &parent, "cancelled");
    }
    // After transfer the parent is detached. Verify the recorded transfer, never reattach it.
    ensure!(
        state == "owned" && cleanup_owner(db, &parent)?.state == "retained",
        FRESH_HOLD
    );
    crate::operations::require_schedule_member_effects_quiescent_in(db, &parent)?;
    require_fresh_tip(db, &task, &base)
}

pub(crate) fn reserve(db: &Connection, attempt: &str, parent: Option<&str>) -> Result<()> {
    let Some((task,workspace,head)) = db.query_row(
        "SELECT a.task_id,w.id,w.worktree_head FROM attempts a JOIN workspaces w ON w.attempt_id=a.id
         JOIN task_workspace_plans p ON p.task_id=a.task_id AND p.reserved_base=a.base_revision
         WHERE a.id=?1 AND a.setup_operation_id IS NULL AND w.base_revision=a.base_revision
           AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'",
        [attempt], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()? else {
        if let Some(parent) = parent {
            ensure!(!managed(db,parent)?,CHANGED);
        }
        return Ok(());
    };
    if let Some(parent) = parent {
        if !managed(db, parent)? {
            return Ok(());
        }
        ensure!(!crate::delivery::round::unfinished(db, parent)?, CHANGED);
        ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM task_branch_owners o
            JOIN rework_workspace_bindings b ON b.parent_attempt_id=o.attempt_id AND b.parent_workspace_id=o.workspace_id
            WHERE o.attempt_id=?1 AND o.task_id=?2 AND o.state='owned' AND o.head=b.worktree_head
                AND b.new_attempt_id=?3 AND b.intent_state='materializing')",
            params![parent,task,attempt],|r| r.get::<_,bool>(0))?,CHANGED);
    }
    let fresh = fresh_parent(db, attempt)?;
    if let Some(previous) = &fresh {
        ensure!(parent.is_none(), CHANGED);
        let (source, base, _) = fresh_binding(db, previous, "cancelled")?;
        ensure!(source == task && base == head, FRESH_HOLD);
    } else if parent.is_none() {
        ensure!(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_branch_owners WHERE task_id=?1 AND state='owned')",
            [&task], |r| r.get::<_, bool>(0),
        )?, FRESH_HOLD);
    }
    let parent = parent.or(fresh.as_deref());
    super::cleanup::require_live(db, &task)?;
    db.execute("INSERT INTO task_branch_owners(attempt_id,task_id,workspace_id,parent,branch,head,generation,state)
        VALUES(?1,?2,?3,?4,?5,?6,?7,'reserved') ON CONFLICT(attempt_id) DO NOTHING",
        params![attempt,task,workspace,parent,task_name(&task),head,uuid::Uuid::new_v4().to_string()])?;
    Ok(())
}

pub(crate) fn managed(db: &Connection, attempt: &str) -> Result<bool> {
    let (managed, required): (bool, bool) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=?1),
         EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=?1) OR
         EXISTS(SELECT 1 FROM attempts a JOIN task_workspace_plans q ON q.task_id=a.task_id
           JOIN workspaces w ON w.attempt_id=a.id
           WHERE a.id=?1 AND a.setup_operation_id IS NULL AND q.reserved_base IS NOT NULL
           AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0)",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(managed || !required, CHANGED);
    Ok(managed)
}

fn read_record(path: &Path) -> Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.len() <= 4096
            && meta.uid() == unsafe { libc::geteuid() },
        CHANGED
    );
    let mut value = String::new();
    file.take(4097).read_to_string(&mut value)?;
    ensure!(value.len() <= 4096, CHANGED);
    Ok(value)
}

fn persist(path: &Path, value: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(value.as_bytes())?;
    file.sync_all()?;
    File::open(path.parent().context(CHANGED)?)?.sync_all()?;
    Ok(())
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
        Ok(_) => Ok(false),
    }
}

// Only used across one inspection and its SQL settlement. Packing may change
// this stamp between operations without changing the durable branch identity.
pub(super) fn ref_storage(common: &Path, name: &str) -> Result<(Option<String>, String)> {
    for relative in [
        "refs",
        "refs/heads",
        "refs/heads/agentpane",
        "logs",
        "logs/refs",
        "logs/refs/heads",
        "logs/refs/heads/agentpane",
    ] {
        let dir = common.join(relative);
        ensure!(
            absent(&dir)? || (dir.canonicalize()? == dir && dir.is_dir()),
            CHANGED
        );
    }
    let reference = format!("refs/heads/{name}");
    let path = common.join(&reference);
    let log = common.join("logs").join(&reference);
    ensure!(
        absent(&path.with_extension("lock"))?
            && absent(&common.join("packed-refs.lock"))?
            && absent(&log.with_extension("lock"))?,
        CHANGED
    );
    if !absent(&log)? {
        let meta = fs::symlink_metadata(&log)?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && log.canonicalize()? == log,
            CHANGED
        );
    }
    let packed = common.join("packed-refs");
    let stamp = if absent(&packed)? {
        None
    } else {
        let meta = fs::symlink_metadata(&packed)?;
        ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == unsafe { libc::geteuid() }
                && packed.canonicalize()? == packed,
            CHANGED
        );
        Some((
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.ctime(),
            meta.ctime_nsec(),
        ))
    };
    let loose = if absent(&path)? {
        None
    } else {
        ensure!(path.canonicalize()? == path, CHANGED);
        let raw = read_record(&path)?;
        let oid = raw.strip_suffix('\n').context(CHANGED)?;
        ensure!(
            matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            CHANGED
        );
        Some(oid.to_owned())
    };
    let key = crate::store::json_hash(&(&loose, stamp))?;
    Ok((loose, key))
}

// Scheduler settlement cannot resolve a packed ref by starting Git under the writer.
pub(crate) fn require_task_head(common: &Path, task: &str, head: &str) -> Result<()> {
    const REVIEW: &str =
        "The saved task branch moved or needs a fresh inspection. Review the replacement.";
    let name = task_name(task);
    ensure!(absent(&common.join("reftable"))?, REVIEW);
    let (loose, stamp) = ref_storage(common, &name)?;
    if let Some(id) = loose {
        ensure!(id == head, REVIEW);
        return Ok(());
    }
    let bytes =
        crate::delivery::regular(&common.join("packed-refs"), 512 * 1024).context(REVIEW)?;
    let raw = std::str::from_utf8(&bytes)?
        .strip_suffix('\n')
        .context(REVIEW)?;
    let key = format!("refs/heads/{name}");
    let descendant = format!("{key}/");
    let oid = |id: &str| {
        matches!(id.len(), 40 | 64)
            && id.len() == head.len()
            && id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && id.bytes().any(|b| b != b'0')
    };
    let mut found = false;
    let mut peelable = false;
    let mut sorted = false;
    let mut previous = "";
    for (index, line) in raw.split('\n').enumerate() {
        if index == 0 && line.starts_with("# pack-refs with:") {
            sorted = line.split_ascii_whitespace().any(|word| word == "sorted");
            continue;
        }
        if let Some(id) = line.strip_prefix('^') {
            ensure!(peelable && oid(id), REVIEW);
            peelable = false;
            continue;
        }
        let (id, reference) = line.split_once(' ').context(REVIEW)?;
        let folded = folded_name(reference);
        ensure!(
            oid(id)
                && reference.starts_with("refs/")
                && !reference.bytes().any(|b| b <= b' ')
                && (!sorted || reference > previous)
                && !folded.starts_with(&descendant),
            REVIEW
        );
        previous = reference;
        peelable = folded != key;
        if folded == key {
            ensure!(!found && reference == key && id == head, REVIEW);
            found = true;
        }
    }
    ensure!(
        found && ref_storage(common, &name)?.1 == stamp && absent(&common.join("reftable"))?,
        REVIEW
    );
    Ok(())
}

pub(super) fn task_tip(root: &Path, common: &Path, name: &str) -> Result<(Option<String>, String)> {
    ensure!(
        name.strip_prefix(PREFIX)
            .is_some_and(|suffix| suffix.len() == 20
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
        CHANGED
    );
    let (loose, key) = ref_storage(common, name)?;
    let oid = exact_head(root, name, CHANGED)?;
    ensure!(
        (loose.is_none() || loose == oid) && ref_storage(common, name)?.1 == key,
        CHANGED
    );
    Ok((oid, key))
}

pub(crate) fn registered(root: &Path, common: &Path, admin: &Path, head: &str) -> Result<()> {
    let name = head.strip_prefix("ref: refs/heads/").context(CHANGED)?;
    ensure!(
        admin.canonicalize()? == admin
            && admin.parent() == Some(common.join("worktrees").as_path())
            && read_record(&admin.join("HEAD"))? == format!("{head}\n")
            && read_record(&root.join(".git"))? == format!("gitdir: {}\n", admin.display()),
        CHANGED
    );
    let oid = task_tip(root, common, name)?.0.context(CHANGED)?;
    ensure!(
        owners(root, common, name)? == 1
            && absent(&admin.join("HEAD.lock"))?
            && absent(&admin.join("agentpane-transfer"))?,
        CHANGED
    );
    let proof = read_record(&admin.join("agentpane-owner"))?;
    let expected = attachment(&proof, &oid, admin, &format!("refs/heads/{name}"))?;
    ensure!(
        read_record(&admin.join("agentpane-attached"))? == expected,
        CHANGED
    );
    Ok(())
}

fn attachment(proof: &str, oid: &str, admin: &Path, reference: &str) -> Result<String> {
    let file = fs::symlink_metadata(admin.join("HEAD"))?;
    crate::store::json_hash(&(proof, oid, file.dev(), file.ino(), reference))
}

fn owners(root: &Path, common: &Path, name: &str) -> Result<usize> {
    inspect_owners(root, common, name, None)
}

pub(crate) fn unregistered(repo: &RepositoryInfo, destination: &Path) -> Result<()> {
    ensure!(absent(destination)?, CHANGED);
    inspect_owners(&repo.root, &repo.common_directory, "", Some(destination))?;
    ensure!(absent(destination)?, CHANGED);
    Ok(())
}

fn inspect_owners(root: &Path, common: &Path, name: &str, exclude: Option<&Path>) -> Result<usize> {
    let registered = registrations(root, common)?;
    if let Some(exclude) = exclude {
        let excluded = folded_name(exclude.to_str().context(CHANGED)?);
        ensure!(
            registered
                .iter()
                .all(|entry| folded_name(&entry.path) != excluded),
            CHANGED
        );
    }
    Ok(registered
        .iter()
        .filter_map(|entry| entry.branch.as_deref())
        .filter(|branch| folded_name(branch) == name)
        .count())
}

#[derive(Clone, PartialEq)]
pub(super) struct Registration {
    pub(super) path: String,
    /// None only for a bare repository, which has no checkout.
    pub(super) head: Option<String>,
    pub(super) branch: Option<String>,
}

pub(super) fn registrations(root: &Path, common: &Path) -> Result<Vec<Registration>> {
    let bytes = reservation::bounded_output(
        read_only_git_command(root)?.args(["worktree", "list", "--porcelain"]),
        1024 * 1024,
    )?;
    let entries = std::str::from_utf8(&bytes)?
        .strip_suffix("\n\n")
        .context(CHANGED)?;
    let mut seen = BTreeSet::new();
    let mut linked = BTreeSet::new();
    let mut found = false;
    let mut registered = Vec::new();
    for (index, record) in entries.split("\n\n").enumerate() {
        let mut lines = record.split('\n');
        let path = lines
            .next()
            .and_then(|s| s.strip_prefix("worktree "))
            .context(CHANGED)?;
        ensure!(
            path.starts_with('/')
                && path
                    .split('/')
                    .skip(1)
                    .all(|part| !matches!(part, "" | "." | ".."))
                && !path.chars().any(char::is_control)
                && seen.insert(folded_name(path)),
            CHANGED
        );
        found |= root.as_os_str() == path;
        if index != 0 {
            linked.insert(path);
        }
        let head = lines.next().context(CHANGED)?;
        if index == 0 && head == "bare" {
            ensure!(lines.next().is_none(), CHANGED);
            registered.push(Registration {
                path: path.to_owned(),
                head: None,
                branch: None,
            });
            continue;
        }
        let oid = head.strip_prefix("HEAD ").context(CHANGED)?;
        ensure!(
            matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()),
            CHANGED
        );
        let state = lines.next().context(CHANGED)?;
        let mut attached = None;
        if state != "detached" {
            let branch = state.strip_prefix("branch refs/heads/").context(CHANGED)?;
            ensure!(
                !branch.is_empty() && !branch.chars().any(char::is_control),
                CHANGED
            );
            attached = Some(branch.to_owned());
        }
        registered.push(Registration {
            path: path.to_owned(),
            head: Some(oid.to_owned()),
            branch: attached,
        });
        for line in lines {
            ensure!(
                matches!(line.split(' ').next(), Some("locked" | "prunable"))
                    && !line.chars().any(char::is_control),
                CHANGED
            );
        }
    }
    ensure!(found, CHANGED);

    // Git 2.33 lacks -z. A literal newline can forge fields or even a whole record.
    let registrations = common.join("worktrees");
    if !absent(&registrations)? {
        ensure!(registrations.canonicalize()? == registrations, CHANGED);
        for entry in fs::read_dir(registrations)? {
            let entry = entry?;
            ensure!(!linked.is_empty() && entry.file_type()?.is_dir(), CHANGED);
            let backlink = read_record(&entry.path().join("gitdir"))?;
            ensure!(
                linked.remove(backlink.strip_suffix("/.git\n").context(CHANGED)?),
                CHANGED
            );
        }
    }
    ensure!(linked.is_empty(), CHANGED);
    Ok(registered)
}

#[cfg(test)]
thread_local! {
    pub(crate) static INTERRUPT_AFTER: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
    pub(super) static AFTER_OWNER_CHECK: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

fn mutation(root: &Path, args: &[&str]) -> Result<()> {
    let mut child = super::workspace_git_command(root)?
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), CHANGED);
            #[cfg(test)]
            if INTERRUPT_AFTER.get() == args[0] {
                INTERRUPT_AFTER.set("");
                anyhow::bail!("Interrupted branch setup");
            }
            return Ok(());
        }
        if start.elapsed() >= std::time::Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Branch update interrupted. Inspect the task worktree before retrying.");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub(crate) struct Owner {
    transfer_baseline: Option<super::cleanup::TransferBaseline>,
    ref_storage: Option<String>,
    generation: String,
    pub(crate) task: String,
    pub(crate) name: String,
    pub(crate) head: String,
    parent: Option<String>,
    state: String,
    pub(crate) repo: RepositoryInfo,
    pub(crate) admin: PathBuf,
    pub(crate) proof: String,
}

struct StoredBranch {
    task: String,
    name: String,
    head: String,
    parent: Option<String>,
    state: String,
    token: String,
    path: String,
    identity: String,
    base: String,
    initial: String,
}

impl StoredBranch {
    fn load(db: &Connection, attempt: &str) -> Result<Self> {
        Ok(db.query_row(
            "SELECT o.task_id,o.branch,o.head,o.parent,o.state,o.generation,w.path,
                w.repository_identity,w.base_revision,w.worktree_head FROM task_branch_owners o
                JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=o.attempt_id
                JOIN attempts a ON a.id=w.attempt_id AND a.task_id=o.task_id AND a.base_revision=w.base_revision
                JOIN task_workspace_plans q ON q.task_id=o.task_id AND q.reserved_base=a.base_revision
                WHERE o.attempt_id=?1 AND (o.parent IS NULL OR o.parent=a.parent_attempt_id)",
            [attempt],
            |r| {
                Ok(Self {
                    task: r.get(0)?,
                    name: r.get(1)?,
                    head: r.get(2)?,
                    parent: r.get(3)?,
                    state: r.get(4)?,
                    token: r.get(5)?,
                    path: r.get(6)?,
                    identity: r.get(7)?,
                    base: r.get(8)?,
                    initial: r.get(9)?,
                })
            },
        )?)
    }

    fn admin(&self, common: &Path) -> Result<PathBuf> {
        let gitdir = read_record(&Path::new(&self.path).join(".git"))?;
        let admin = PathBuf::from(
            gitdir
                .trim_end_matches('\n')
                .strip_prefix("gitdir: ")
                .context(CHANGED)?,
        );
        ensure!(
            admin.canonicalize()? == admin
                && admin.parent() == Some(common.join("worktrees").as_path())
                && fs::symlink_metadata(&admin)?.uid() == unsafe { libc::geteuid() },
            CHANGED
        );
        Ok(admin)
    }

    fn proof(&self, db: &Connection, attempt: &str, source: &RepositoryInfo) -> Result<String> {
        let physical = crate::delivery::generation(db, attempt, false)?;
        let lineage = if let Some(previous) = &self.parent {
            Some(db.query_row("SELECT s.id,s.manifest_hash,o.generation FROM rework_intents r
                JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=r.parent_attempt_id
                JOIN task_branch_owners o ON o.attempt_id=s.attempt_id AND o.workspace_id=s.workspace_id
                WHERE r.new_attempt_id=?1 AND r.parent_attempt_id=?2 AND s.complete=1
                  AND s.workspace_hash=s.manifest_hash AND s.original_base=?3 AND s.candidate_head=?4
                UNION ALL
                SELECT 'fresh_plan',d.operation_id,o.generation FROM trip_progression_decisions d
                JOIN task_branch_owners o ON o.attempt_id=d.attempt_id AND o.task_id=d.task_id
                JOIN attempts p ON p.id=o.attempt_id AND p.task_id=o.task_id
                WHERE p.id=?2 AND p.status='cancelled' AND d.action='fresh_plan' AND d.gate='planning'
                  AND p.base_revision=?3 AND o.head=?4 AND ?3=?4
                  AND NOT EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=?1)",
                params![attempt,previous,self.base,self.initial],
                |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?)
        } else {
            None
        };
        let review: String = db.query_row(
            "SELECT q.review_json FROM task_workspace_plans q
            JOIN task_starting_branches b ON b.task_id=q.task_id AND b.branch=q.branch
            WHERE q.task_id=?1 AND q.reserved_base=?2",
            params![self.task, self.base],
            |r| r.get(0),
        )?;
        crate::store::json_hash(&(
            "task_branch_v6",
            physical,
            &self.token,
            attempt,
            &self.task,
            &self.name,
            &self.parent,
            &self.base,
            &self.initial,
            lineage,
            review,
            checkout_identity(source)?,
        ))
    }
}

impl Owner {
    fn load(db: &Connection, attempt: &str, fresh: bool) -> Result<Self> {
        Self::load_for_head(db, attempt, fresh, None)
    }

    fn load_for_head(
        db: &Connection,
        attempt: &str,
        fresh: bool,
        promoted: Option<&str>,
    ) -> Result<Self> {
        let saved = StoredBranch::load(db, attempt)?;
        #[cfg(test)]
        if let Some(delay) = crate::checks::DURING_BRANCH.take() {
            delay();
        }
        let repo = inspect_for_registration(Path::new(&saved.path))?;
        let (source, _) = reservation::project(db, &saved.task)?;
        ensure!(
            repo.root == Path::new(&saved.path)
                && repo.identity == saved.identity
                && source.identity == saved.identity
                && repo.root != source.root
                && repo.root.file_name().is_some_and(|s| s == attempt)
                && saved.name == task_name(&saved.task)
                && (repo.head == saved.head || promoted == Some(repo.head.as_str()))
                && (saved.state != "reserved" || saved.head == saved.initial),
            CHANGED
        );
        let admin = saved.admin(&repo.common_directory)?;
        let proof = saved.proof(db, attempt, &source)?;
        let marker = admin.join("agentpane-owner");
        if fresh {
            ensure!(repo.branch.is_none() && saved.state == "reserved", CHANGED);
            ensure!(
                owners(&repo.root, &repo.common_directory, &saved.name)? <= 1,
                CHANGED
            );
            persist(&marker, &proof).context(
                "Could not save workspace ownership. Keep the task copy and check recovery.",
            )?;
        }
        ensure!(read_record(&marker)? == proof, CHANGED);
        let ref_storage = if repo.branch.is_some() {
            let (oid, storage) = task_tip(&repo.root, &repo.common_directory, &saved.name)?;
            ensure!(
                repo.branch.as_ref() == Some(&saved.name) && oid.as_ref() == Some(&repo.head),
                CHANGED
            );
            Some(storage)
        } else {
            None
        };
        Ok(Self {
            transfer_baseline: None,
            ref_storage,
            generation: saved.token,
            task: saved.task,
            name: saved.name,
            head: saved.head,
            parent: saved.parent,
            state: saved.state,
            repo,
            admin,
            proof,
        })
    }

    fn reference(&self) -> String {
        format!("refs/heads/{}", self.name)
    }

    fn check_ref(&self) -> Result<()> {
        if let Some(storage) = &self.ref_storage {
            ensure!(
                self.head == self.repo.head
                    && ref_storage(&self.repo.common_directory, &self.name)?.1 == *storage,
                CHANGED
            );
        } else {
            let (oid, _) = task_tip(&self.repo.root, &self.repo.common_directory, &self.name)?;
            ensure!(oid.as_ref() == Some(&self.head), CHANGED);
        }
        Ok(())
    }

    fn transfer_to(&self, child: &Self) -> Result<String> {
        self.check_ref()?;
        self.transfer_record(child)
    }

    fn transfer_record(&self, child: &Self) -> Result<String> {
        crate::store::json_hash(&(
            &self.proof,
            &child.proof,
            read_record(&self.admin.join("agentpane-attached"))?,
            &self.head,
            self.reference(),
        ))
    }

    fn pending_attachment(&self) -> Result<String> {
        self.check_ref()?;
        crate::store::json_hash(&("attach", &self.proof, &self.head, self.reference()))
    }

    fn attachment_matches(&self) -> Result<bool> {
        let value = read_record(&self.admin.join("agentpane-attached"))?;
        Ok(value == self.attached()? || value == self.pending_attachment()?)
    }

    fn attached(&self) -> Result<String> {
        self.check_ref()?;
        let head = self.admin.join("HEAD");
        ensure!(
            read_record(&head)? == format!("ref: {}\n", self.reference())
                && absent(&self.admin.join("HEAD.lock"))?
                && owners(&self.repo.root, &self.repo.common_directory, &self.name)? == 1,
            CHANGED
        );
        attachment(&self.proof, &self.head, &self.admin, &self.reference())
    }

    pub(crate) fn for_round(
        db: &Connection,
        attempt: &str,
        promoted: Option<&str>,
    ) -> Result<Self> {
        let mut owner = Self::load_for_head(db, attempt, false, promoted)?;
        ensure!(
            owner.state == "owned"
                && absent(&owner.admin.join("agentpane-transfer"))?
                && owner.repo.branch.as_deref() == Some(owner.name.as_str()),
            CHANGED
        );
        owner.head.clone_from(&owner.repo.head);
        owner.attached()?;
        Ok(owner)
    }

    pub(crate) fn attachment(&self) -> Result<String> {
        self.attached()
    }

    pub(crate) fn check_attachment(&self, before: &str, after: Option<&str>) -> Result<bool> {
        let recorded = read_record(&self.admin.join("agentpane-attached"))?;
        ensure!(
            recorded == before || Some(recorded.as_str()) == after,
            CHANGED
        );
        Ok(recorded == before)
    }

    pub(crate) fn advance_attachment(&self, before: &str, after: &str) -> Result<()> {
        let path = self.admin.join("agentpane-attached");
        ensure!(self.attached()? == after, CHANGED);
        if self.check_attachment(before, Some(after))? {
            crate::config::atomic_write_mode(&path, after.as_bytes(), Some(0o600))?;
        }
        self.verify()
    }

    pub(crate) fn verify(&self) -> Result<()> {
        ensure!(self.state == "owned", CHANGED);
        self.verify_attached()
    }

    fn verify_attached(&self) -> Result<()> {
        ensure!(
            absent(&self.admin.join("agentpane-transfer"))?
                && self.repo.branch.as_deref() == Some(self.name.as_str())
                && read_record(&self.admin.join("agentpane-attached"))? == self.attached()?,
            CHANGED
        );
        Ok(())
    }
}

// Only the creator may issue a generation. A retry must prove the original one.
pub(crate) fn stage(store: &crate::store::Store, attempt: &str, fresh: bool) -> Result<()> {
    if !managed(&*store.lock()?, attempt)? {
        return Ok(());
    }
    if fresh {
        let mut connection = store.admission_connection()?;
        let tx = connection.transaction()?;
        crate::delivery::generation(&tx, attempt, true)?;
        tx.commit()?;
    }
    let reader = store.independent_reader()?;
    let db = &*reader.lock()?;
    let owner = Owner::load(db, attempt, fresh)?;
    if fresh || owner.repo.branch.is_none() {
        crate::service::ownership::record_branch(
            &reservation::project(db, &owner.task)?.0,
            &owner.repo.root,
            &owner.proof,
            fresh,
        )
        .context("Could not save workspace ownership. Keep this copy and check recovery.")?;
    }
    if owner.state == "owned" {
        owner.verify()?;
        return super::overlay::freeze(store, db, attempt, &owner);
    }
    ensure!(owner.state == "reserved", CHANGED);
    if owner.parent.is_none() || fresh_parent(db, attempt)?.is_some() {
        let key = attachment_key(db, attempt)?;
        let attached = attach_files(db, attempt)?;
        let mut connection = store.admission_connection()?;
        let tx = connection.transaction()?;
        settle_attachment(&tx, attempt, &key, &attached)?;
        tx.commit()?;
        super::overlay::freeze(store, db, attempt, &attached)?;
    } else {
        verify_preparation(db, attempt)?;
    }
    Ok(())
}

pub(crate) fn verify_preparation(db: &Connection, attempt: &str) -> Result<()> {
    if !managed(db, attempt)? {
        return Ok(());
    }
    let owner = Owner::load(db, attempt, false)?;
    if owner.state == "owned" {
        return owner.verify();
    }
    ensure!(owner.state == "reserved", CHANGED);
    let previous = Owner::load(db, owner.parent.as_deref().context(CHANGED)?, false)?;
    ensure!(
        previous.state == "owned" && previous.head == owner.head && previous.task == owner.task,
        CHANGED
    );
    let transfer = previous.admin.join("agentpane-transfer");
    if absent(&transfer)? {
        ensure!(owner.repo.branch.is_none(), CHANGED);
        return previous.verify();
    }
    ensure!(
        read_record(&transfer)? == previous.transfer_to(&owner)?,
        CHANGED
    );
    if owner.repo.branch.is_some() {
        ensure!(
            owner.repo.branch.as_deref() == Some(owner.name.as_str())
                && owner.attachment_matches()?,
            CHANGED
        );
    }
    Ok(())
}

// An interrupted SQL commit may leave an already attached child. Only this
// exact handoff can be settled on receipt replay without renewing setup.
pub(crate) fn transferred(db: &Connection, attempt: &str) -> Result<bool> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_branch_owners o
        JOIN delivery_workspaces d ON d.workspace_id=o.workspace_id
        WHERE o.attempt_id=?1 AND o.parent IS NOT NULL AND o.state='reserved')",
        [attempt],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    let child = Owner::load(db, attempt, false)?;
    if child.repo.branch.is_none() {
        return Ok(false);
    }
    let parent = Owner::load(db, child.parent.as_deref().context(CHANGED)?, false)?;
    ensure!(
        parent.state == "owned"
            && parent.task == child.task
            && parent.head == child.head
            && parent.repo.branch.is_none()
            && read_record(&parent.admin.join("HEAD"))? == format!("{}\n", parent.head)
            && read_record(&parent.admin.join("agentpane-transfer"))?
                == parent.transfer_to(&child)?
            && child.repo.branch.as_deref() == Some(child.name.as_str())
            && absent(&child.admin.join("agentpane-transfer"))?
            && absent(&parent.admin.join("HEAD.lock"))?
            && child.attachment_matches()?,
        CHANGED
    );
    Ok(true)
}

pub(crate) fn attachment_key(db: &Connection, attempt: &str) -> Result<String> {
    let fresh = fresh_parent(db, attempt)?;
    let previous = fresh
        .as_deref()
        .map(|parent| fresh_binding(db, parent, "cancelled"))
        .transpose()?;
    Ok(db.query_row("SELECT json_array(t.version,t.lifecycle,t.attention,a.status,w.id,w.path,
        w.state,w.base_revision,w.worktree_head,w.repository_identity,o.branch,o.head,o.generation,
        o.parent,p.generation,p.head,p.state,d.generation,c.id,c.state,c.attempt_id,c.separate_workspace,
        q.reserved_base,q.review_json,w.policy_json,s.state,s.inventory_json,?3)
        FROM task_branch_owners o JOIN attempts a ON a.id=o.attempt_id AND a.task_id=o.task_id
        JOIN tasks t ON t.id=o.task_id JOIN workspaces w ON w.id=o.workspace_id
        JOIN delivery_workspaces d ON d.workspace_id=w.id
        JOIN task_workspace_plans q ON q.task_id=t.id
        LEFT JOIN task_branch_owners p ON p.attempt_id=o.parent
        LEFT JOIN workspace_setup_runs s ON s.workspace_id=w.id
        JOIN claims c ON c.attempt_id=CASE WHEN o.parent=?2 THEN o.attempt_id ELSE coalesce(o.parent,o.attempt_id) END AND c.task_id=t.id
            AND c.repository_identity=w.repository_identity
        WHERE o.attempt_id=?1 AND o.state='reserved' AND ((?2 IS NULL AND o.parent IS NULL AND c.state IN ('reserved','unknown','running')) OR
            (p.state='owned' AND p.head=o.head AND ((?2 IS NULL AND c.state='running') OR
              (o.parent=?2 AND c.state IN ('reserved','unknown') AND w.state IN ('reserved','recovery_required','unknown')
               AND a.status IN ('workspace_reserved','needs_recovery') AND w.base_revision=o.head
               AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)))))",
        params![attempt,fresh,previous.map(|(_,_,claim)| claim)], |r| r.get(0))?)
}

pub(crate) fn attach_files(db: &Connection, attempt: &str) -> Result<Owner> {
    ensure!(db.is_autocommit() && managed(db, attempt)?, CHANGED);
    let owner = Owner::load(db, attempt, false)?;
    ensure!(owner.state == "reserved", CHANGED);
    let _write =
        crate::snapshot::comparison::delivery::repository_lock(&owner.repo.common_directory)?;
    crate::delivery::require_local_write(db, attempt)?;
    let reference = owner.reference();
    let root = &owner.repo.root;
    let marker = owner.admin.join("agentpane-attached");
    ensure!(
        absent(&owner.admin.join("agentpane-transfer"))? && absent(&owner.admin.join("HEAD.lock"))?,
        CHANGED
    );
    if owner.repo.branch.is_none() {
        ensure!(
            read_record(&owner.admin.join("HEAD"))? == format!("{}\n", owner.head),
            CHANGED
        );
    } else {
        ensure!(
            owner.repo.branch.as_deref() == Some(owner.name.as_str())
                && owner.attachment_matches()?,
            CHANGED
        );
    }
    let mut detached = None;
    if let Some(parent) = &owner.parent {
        let fresh = fresh_parent(db, attempt)?;
        if let Some(previous) = &fresh {
            ensure!(previous == parent, CHANGED);
            fresh_checks(db, parent, "cancelled")?;
            attachment_key(db, attempt)?;
        }
        let old = Owner::load(db, parent, false)?;
        crate::delivery::round::check_marker(db, parent, &old.admin)?;
        ensure!(!crate::delivery::round::unfinished(db, parent)?, CHANGED);
        ensure!(
            old.state == "owned" && old.task == owner.task && old.head == owner.head,
            CHANGED
        );
        let transfer = old.admin.join("agentpane-transfer");
        let mut previous = None;
        if absent(&transfer)? {
            old.verify()?;
            ensure!(owner.repo.branch.is_none(), CHANGED);
            // Fresh planning has no sealed candidate inventory to advance.
            if fresh.is_none() {
                previous = super::cleanup::registration_file(&old.admin.join("HEAD"));
            }
            persist(&transfer, &old.transfer_to(&owner)?)?;
        }
        let marker = previous
            .as_ref()
            .and_then(|_| super::cleanup::registration_file(&transfer));
        let mut detached_head = None;
        let mut transfer_log = None;
        ensure!(read_record(&transfer)? == old.transfer_to(&owner)?, CHANGED);
        if old.repo.branch.is_some() {
            ensure!(
                old.repo.branch.as_deref() == Some(owner.name.as_str())
                    && old.attached()? == read_record(&old.admin.join("agentpane-attached"))?,
                CHANGED
            );
            let message = format!("agentpane-transfer {}", old.transfer_to(&owner)?);
            let before = super::cleanup::transfer_logs(&old.admin);
            let writer = reservation::bounded_output(
                read_only_git_command(&old.repo.root)?.args(["var", "GIT_COMMITTER_IDENT"]),
                4096,
            );
            mutation(
                &old.repo.root,
                &[
                    "update-ref",
                    "--no-deref",
                    "-m",
                    &message,
                    "HEAD",
                    &old.head,
                    &old.head,
                ],
            )?;
            detached_head = super::cleanup::registration_file(&old.admin.join("HEAD"));
            if let (Ok(logs), Ok(writer)) = (before, writer) {
                transfer_log =
                    super::cleanup::verify_transfer_log(&old, logs, &writer, &message).ok();
            }
        }
        ensure!(
            read_record(&old.admin.join("HEAD"))? == format!("{}\n", old.head),
            CHANGED
        );
        let record = old.transfer_to(&owner)?;
        ensure!(read_record(&transfer)? == record, CHANGED);
        crate::service::ownership::record_branch(
            &reservation::project(db, &owner.task)?.0,
            &old.repo.root,
            &old.proof,
            false,
        )?;
        if let (Some(before), Some(after), Some(marker), Some(log)) =
            (previous, detached_head, marker, transfer_log)
        {
            detached = Some((old, before, after, marker, record, log));
        }
    } else if owner.repo.branch.is_none() {
        ensure!(
            owner.repo.branch.is_none()
                && absent(&owner.admin.join("agentpane-transfer"))?
                && owners(&owner.repo.root, &owner.repo.common_directory, &owner.name)? == 0,
            CHANGED
        );
        let log = owner.repo.common_directory.join("logs").join(&reference);
        let zero = "0".repeat(owner.head.len());
        let intent = format!("create {}", owner.proof);
        if absent(&marker)? {
            vacant(&owner.repo, &owner.task)?;
            ensure!(absent(&log)?, CHANGED);
            persist(&marker, &intent)?;
        }
        if task_tip(root, &owner.repo.common_directory, &owner.name)?
            .0
            .is_none()
        {
            ensure!(read_record(&marker)? == intent && absent(&log)?, CHANGED);
            vacant(&owner.repo, &owner.task)?;
            mutation(
                root,
                &[
                    "update-ref",
                    "--create-reflog",
                    "-m",
                    &intent,
                    "--no-deref",
                    &reference,
                    &owner.head,
                    &zero,
                ],
            )?;
        }
        let entry = read_record(&log)?;
        ensure!(
            log.canonicalize()? == log
                && entry.lines().count() == 1
                && entry.starts_with(&format!("{zero} {} ", owner.head))
                && entry.ends_with(&format!("\t{intent}\n")),
            CHANGED
        );
    }
    owner.check_ref()?;
    if owner.repo.branch.is_none() {
        ensure!(
            owners(&owner.repo.root, &owner.repo.common_directory, &owner.name)? == 0
                && read_record(&owner.admin.join("HEAD"))? == format!("{}\n", owner.head),
            CHANGED
        );
        let pending = owner.pending_attachment()?;
        if owner.parent.is_some() && absent(&marker)? {
            persist(&marker, &pending)?;
        } else if owner.parent.is_none()
            && read_record(&marker)? == format!("create {}", owner.proof)
        {
            crate::config::atomic_write_mode(&marker, pending.as_bytes(), Some(0o600))?;
        }
        ensure!(read_record(&marker)? == pending, CHANGED);
        mutation(root, &["symbolic-ref", "HEAD", &reference])?;
    }
    if read_record(&marker)? == owner.pending_attachment()? {
        crate::config::atomic_write_mode(&marker, owner.attached()?.as_bytes(), Some(0o600))?;
    }
    ensure!(read_record(&marker)? == owner.attached()?, CHANGED);
    crate::service::ownership::record_branch(
        &reservation::project(db, &owner.task)?.0,
        root,
        &owner.proof,
        false,
    )?;
    let mut current = Owner::load(db, attempt, false)?;
    ensure!(
        current.proof == owner.proof
            && current.head == owner.head
            && current.repo.branch.as_deref() == Some(owner.name.as_str())
            && read_record(&marker)? == current.attached()?,
        CHANGED
    );
    drop(_write);
    if let Some((old, before, after, marker, record, log)) = detached {
        // Missing inventory holds automatic deletion, never the verified transfer.
        current.transfer_baseline =
            super::cleanup::transferred(&old, before, after, marker, &record, log).ok();
    }
    Ok(current)
}

pub(crate) fn check_attachment(db: &Connection, attempt: &str, owner: &Owner) -> Result<()> {
    ensure!(owner.ref_storage.is_some(), CHANGED);
    crate::delivery::generation(db, attempt, false)?;
    owner.check_ref()?;
    check_records(&owner.admin, &owner.proof, &owner.head, &owner.reference())
}

fn check_records(admin: &Path, proof: &str, head: &str, reference: &str) -> Result<()> {
    ensure!(
        read_record(&admin.join("agentpane-owner"))? == proof
            && read_record(&admin.join("HEAD"))? == format!("ref: {reference}\n")
            && absent(&admin.join("HEAD.lock"))?
            && absent(&admin.join("agentpane-transfer"))?
            && read_record(&admin.join("agentpane-attached"))?
                == attachment(proof, head, admin, reference)?,
        CHANGED
    );
    Ok(())
}

pub(crate) fn settle_attachment(
    db: &Connection,
    attempt: &str,
    key: &str,
    owner: &Owner,
) -> Result<()> {
    ensure!(
        !db.is_autocommit() && attachment_key(db, attempt)? == key,
        CHANGED
    );
    check_attachment(db, attempt, owner)?;
    if let (Some(parent), Some(baseline)) = (&owner.parent, &owner.transfer_baseline) {
        baseline.save(db, parent)?;
    }
    let retained = db.execute(
        "UPDATE task_branch_owners SET state='retained' WHERE state='owned'
        AND attempt_id=(SELECT parent FROM task_branch_owners WHERE attempt_id=?1)",
        [attempt],
    )?;
    ensure!(retained == usize::from(owner.parent.is_some()), CHANGED);
    ensure!(
        db.execute(
            "UPDATE task_branch_owners SET state='owned' WHERE attempt_id=?1 AND state='reserved'",
            [attempt]
        )? == 1,
        CHANGED
    );
    Ok(())
}

pub(crate) fn verify(db: &Connection, attempt: &str) -> Result<()> {
    prepare_acceptance(db, attempt).map(drop)
}

pub(crate) fn verify_transfers_for_end(db: &Connection, task: &str) -> Result<()> {
    let mut parents = db.prepare(
        "SELECT attempt_id FROM task_branch_owners WHERE task_id=?1 AND state='retained'",
    )?;
    for attempt in parents.query_map([task], |row| row.get::<_, String>(0))? {
        cleanup_owner(db, &attempt?)?;
    }
    Ok(())
}

pub(super) fn cleanup_owner(db: &Connection, attempt: &str) -> Result<Owner> {
    let owner = Owner::load(db, attempt, false)?;
    ensure!(!crate::delivery::round::unfinished(db, attempt)?, CHANGED);
    crate::delivery::round::check_marker(db, attempt, &owner.admin)?;
    if owner.state == "retained" && owner.repo.branch.is_some() {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_ends e JOIN task_end_attempts a
            ON a.task_id=e.task_id WHERE e.task_id=?1 AND e.phase='ended' AND a.attempt_id=?2
            AND NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE parent=?2))",
                params![owner.task, attempt],
                |r| r.get::<_, bool>(0)
            )?,
            CHANGED
        );
        owner.verify_attached()?;
    } else if owner.state == "retained" {
        let child: String = db.query_row(
            "SELECT attempt_id FROM task_branch_owners WHERE parent=?1 AND state IN ('owned','retained')
             GROUP BY parent HAVING count(*)=1", [attempt], |r| r.get(0),
        )?;
        let next = Owner::load(db, &child, false)?;
        ensure!(
            owner.repo.branch.is_none()
                && owner.task == next.task
                && read_record(&owner.admin.join("HEAD"))? == format!("{}\n", owner.head)
                && absent(&owner.admin.join("HEAD.lock"))?
                && read_record(&owner.admin.join("agentpane-transfer"))?
                    == owner.transfer_record(&next)?,
            CHANGED
        );
        ensure!(
            owners(&owner.repo.root, &owner.repo.common_directory, &owner.name)? == 1,
            CHANGED
        );
    } else {
        owner.verify()?;
    }
    Ok(owner)
}

// The parent's generation and the proof used by Owner::load_for_head can
// change independently of the current branch owner.
pub(crate) fn check_lineage(db: &Connection, attempt: &str) -> Result<Option<String>> {
    Ok(db.query_row(
        "SELECT json_array(o.parent,a.parent_attempt_id,p.task_id,p.status,p.base_revision,
             prev.generation,prev.workspace_id,prev.task_id,prev.head,prev.state,
             (SELECT json_group_array(json_array(r.operation_id,r.parent_attempt_id,r.state,
                r.snapshot_id,s.attempt_id,s.workspace_id,s.complete,s.manifest_hash,
                s.workspace_hash,s.original_base,s.candidate_head) ORDER BY r.rowid)
              FROM rework_intents r LEFT JOIN snapshots s ON s.id=r.snapshot_id
              WHERE r.new_attempt_id=o.attempt_id),
             (SELECT json_group_array(json_array(d.operation_id,d.task_id) ORDER BY d.rowid)
              FROM trip_progression_decisions d WHERE d.attempt_id=o.parent
                AND d.action='fresh_plan' AND d.gate='planning'))
         FROM task_branch_owners o JOIN attempts a ON a.id=o.attempt_id
         LEFT JOIN attempts p ON p.id=o.parent LEFT JOIN task_branch_owners prev ON prev.attempt_id=p.id
         WHERE o.attempt_id=?1 AND o.parent IS NOT NULL",
        [attempt], |r| r.get(0),
    ).optional()?)
}

pub(crate) fn verify_active(db: &Connection, attempt: &str) -> Result<()> {
    inspect_active(db, attempt).map(drop)
}

// Desktop polls can detect a stale binding locally. Only a live Git inspection
// can prove commit identity and exclusive ownership and produce an Owner.
pub(crate) fn observe_active(db: &Connection, attempt: &str) -> Result<()> {
    if !active(db, attempt)? {
        return Ok(());
    }
    let saved = StoredBranch::load(db, attempt)?;
    let path = Path::new(&saved.path);
    let common = Path::new(saved.identity.strip_prefix("git:").context(CHANGED)?);
    ensure!(
        saved.state == "owned"
            && saved.name == task_name(&saved.task)
            && path.file_name().is_some_and(|name| name == attempt)
            && path.canonicalize()? == path
            && common.canonicalize()? == common,
        CHANGED
    );
    let source = db.query_row(
        "SELECT p.repository_path,p.base_revision FROM projects p JOIN tasks t ON t.project_id=p.id
         WHERE t.id=?1 AND p.repository_identity=?2",
        params![saved.task, saved.identity],
        |row| {
            Ok(RepositoryInfo {
                root: PathBuf::from(row.get::<_, String>(0)?),
                common_directory: common.to_owned(),
                identity: saved.identity.clone(),
                head: row.get(1)?,
                branch: None,
                dirty: false,
            })
        },
    )?;
    ensure!(
        source.root != path && source.root.canonicalize()? == source.root,
        CHANGED
    );
    super::cleanup::require_live(db, &saved.task)?;
    let admin = saved.admin(common)?;
    let proof = saved.proof(db, attempt, &source)?;
    require_task_head(common, &saved.task, &saved.head)?;
    let reference = format!("refs/heads/{}", saved.name);
    check_records(&admin, &proof, &saved.head, &reference)?;
    crate::delivery::round::check_marker(db, attempt, &admin)
}

fn active(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(managed(db,attempt)? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_branch_owners o JOIN workspaces w ON w.id=o.workspace_id
        WHERE o.attempt_id=?1 AND (o.state='owned' OR (o.state='reserved' AND w.state='ready')))",
        [attempt],
        |r| r.get::<_, bool>(0),
    )?)
}

pub(super) fn inspect_active(db: &Connection, attempt: &str) -> Result<Option<Owner>> {
    if active(db, attempt)? {
        prepare_acceptance(db, attempt)
    } else {
        Ok(None)
    }
}

// Re-read the actual ref and ownership records under the short write transaction.
// Full Git inspection took place in the read transaction.
pub(super) fn recheck_active(
    db: &Connection,
    attempt: &str,
    inspected: Option<&Owner>,
) -> Result<()> {
    ensure!(active(db, attempt)? == inspected.is_some(), CHANGED);
    if let Some(owner) = inspected {
        super::cleanup::require_live(db, &owner.task)?;
        check_attachment(db, attempt, owner)?;
        crate::delivery::round::check_marker(db, attempt, &owner.admin)?;
    }
    Ok(())
}

pub(crate) fn prepare_acceptance(db: &Connection, attempt: &str) -> Result<Option<Owner>> {
    if !managed(db, attempt)? {
        return Ok(None);
    }
    let owner = Owner::load(db, attempt, false)?;
    super::cleanup::require_live(db, &owner.task)?;
    owner.verify()?;
    #[cfg(test)]
    if let Some(change) = AFTER_OWNER_CHECK.take() {
        change();
    }
    crate::delivery::round::check_marker(db, attempt, &owner.admin)?;
    Ok(Some(owner))
}

pub(crate) fn accept(
    db: &Connection,
    attempt: &str,
    now: &str,
    inspected: Option<Owner>,
) -> Result<()> {
    ensure!(managed(db, attempt)? == inspected.is_some(), CHANGED);
    let Some(owner) = inspected else {
        db.execute("UPDATE claims SET state='complete',updated_at=?1 WHERE attempt_id=?2 AND state='running'",
            params![now,attempt])?;
        return Ok(());
    };
    check_attachment(db, attempt, &owner)?;
    crate::delivery::round::require(db, attempt)?;
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM task_branch_owners o
        JOIN claims c ON c.attempt_id=o.attempt_id AND c.task_id=o.task_id
        JOIN attempts a ON a.id=c.attempt_id JOIN snapshots s ON s.id=a.accepted_snapshot_id
        JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id
        WHERE o.attempt_id=?1 AND w.state='ready' AND c.state='running'
          AND o.state='owned' AND o.generation=?2 AND o.head=?3 AND o.branch=?4 AND o.task_id=?5
          AND w.path=?6 AND w.repository_identity=?7 AND a.candidate_hash=s.manifest_hash
          AND c.repository_identity=w.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
          AND s.attempt_id=a.id AND s.complete=1 AND s.workspace_id=w.id AND s.workspace_hash=s.manifest_hash
          AND s.original_base=w.base_revision AND s.candidate_head=o.head AND s.snapshot_base=o.head)",
        params![attempt,owner.generation,owner.head,owner.name,owner.task,owner.repo.root.to_str(),owner.repo.identity],
        |r| r.get::<_,bool>(0))?, "The accepted result no longer matches the owned task branch.");
    crate::scheduler::run_controls::settle_places(db)?;
    Ok(())
}
