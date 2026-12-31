use super::reset_state::Identity;
use super::*;
use anyhow::ensure;
use rusqlite::Connection;
use std::collections::BTreeSet;

const LIST_LIMIT: usize = 32;
const ENTRY_LIMIT: usize = 100_000;

#[derive(Default, Serialize)]
pub(super) struct Item {
    pub kind: &'static str,
    id: Option<String>,
    task_id: Option<String>,
    active: Option<bool>,
    pub(super) title: Option<String>,
    pub state: Option<String>,
    version: Option<i64>,
    pub path: Option<PathBuf>,
    pub identity: Option<Identity>,
    pub bytes: Option<u64>,
    pub reason: Option<&'static str>,
    manifest_sha256: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Listing {
    total: Option<u64>,
    limit: usize,
    pub truncated: bool,
    #[serde(serialize_with = "list_seal")]
    seal: Sha256,
    pub items: Vec<Item>,
}

fn list_seal<S: serde::Serializer>(
    seal: &Sha256,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex::encode(seal.clone().finalize()))
}

impl Default for Listing {
    fn default() -> Self {
        Self {
            total: Some(0),
            limit: LIST_LIMIT,
            truncated: false,
            seal: Sha256::new(),
            items: Vec::new(),
        }
    }
}

impl Listing {
    pub fn file(
        &mut self,
        kind: &'static str,
        path: &Path,
        identity: Option<Identity>,
        bytes: Option<u64>,
        manifest_sha256: Option<String>,
        reason: Option<&'static str>,
    ) -> Result<()> {
        self.push(Item {
            kind,
            path: Some(path.to_owned()),
            identity,
            bytes,
            manifest_sha256,
            reason,
            ..Item::default()
        })
    }

    fn incomplete(&mut self) {
        self.total = None;
        self.truncated = true;
    }

    fn push(&mut self, item: Item) -> Result<()> {
        if let Some(total) = &mut self.total {
            *total += 1;
        }
        let encoded = serde_json::to_vec(&item)?;
        self.seal.update(&encoded);
        if self.items.len() == self.limit || encoded.len() > 4096 {
            self.truncated = true;
        } else {
            self.items.push(item);
        }
        Ok(())
    }
}

#[derive(Default, Serialize)]
pub(super) struct Summary {
    #[serde(skip)]
    pub sessions: Vec<(String, String)>,
    #[serde(skip)]
    pub exports: Vec<(String, String, String)>,
    #[serde(skip)]
    pub managed: Vec<(PathBuf, PathBuf, String)>,
    #[serde(skip)]
    pub project_roots: Vec<PathBuf>,
    #[serde(skip)]
    pub check_hold: bool,
    #[serde(skip)]
    pub parked: bool,
    #[serde(skip)]
    pub external_hold: bool,
    revision: i64,
    projects: u64,
    tasks: u64,
    queued_tasks: u64,
    draft_tasks: u64,
    saved_ideas: u64,
    active_tasks: u64,
    active_checks: u64,
    active_sessions: u64,
    active_chats: u64,
    chats: u64,
    unapplied_results: u64,
    workspaces: u64,
    pub(super) unresolved: bool,
    pub items: Listing,
}

impl Summary {
    pub fn needs_shutdown(&self) -> bool {
        self.unresolved
            || self.active_tasks > 0
            || self.active_sessions > 0
            || self.active_chats > 0
            || self.active_checks > 0
    }
}

pub(super) fn read_summary(
    db: &Connection,
    paths: &InstancePaths,
    deadline: Instant,
) -> Result<Summary> {
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, u64>(0));
    let parked = count("SELECT EXISTS(SELECT 1 FROM parked_claims)")? != 0;
    let mut summary = Summary {
        revision: crate::store::read_state_revision(db)?,
        parked,
        external_hold: shutdown::unverified_retirement(db)? || crate::delivery::reconcile::require_settled(paths).is_err(),
        check_hold: count("SELECT EXISTS(SELECT 1 FROM check_runs)")? != 0
            && crate::supervisor::system_boot_identity()
                .and_then(|boot| if parked {
                    shutdown::check_births(db, &boot, true)
                } else {
                    shutdown::verify_check_births(db, &boot)
                })
                .is_err(),
        projects: count("SELECT count(*) FROM projects WHERE internal_purpose IS NULL")?,
        saved_ideas: count("SELECT count(*) FROM ideas WHERE snapshot_json IS NOT NULL AND converted_task_id IS NULL")?,
        chats: count("SELECT count(*) FROM chats")?,
        active_chats: count("SELECT count(*) FROM chats WHERE state!='closed'")?,
        active_sessions: count("SELECT count(*) FROM sessions WHERE status NOT IN ('exited','launch_failed')")?,
        unresolved: db.query_row(
            "SELECT EXISTS(SELECT 1 FROM occupied_claims)
              OR EXISTS(SELECT 1 FROM workspace_setup_runs WHERE state='preparing')
              OR EXISTS(SELECT 1 FROM recovery_records WHERE state='attention_required')
              OR EXISTS(SELECT 1 FROM launch_permits WHERE state='issued')
              OR EXISTS(SELECT 1 FROM resume_invocations WHERE state NOT IN ('exited','proven_nondelivery'))
              OR EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE state IN ('opening','open','unknown'))
              OR EXISTS(SELECT 1 FROM delivery_holds)",
            [], |row| row.get(0),
        )?,
        ..Summary::default()
    };
    read_tasks(db, deadline, &mut summary)?;
    let unapplied = unapplied_sql(db)?;
    for (kind, sql, total) in [
        ("check", "SELECT c.id,c.status,a.task_id,t.title FROM check_runs c
           JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
           WHERE c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous') ORDER BY c.id",
           &mut summary.active_checks),
        ("result", unapplied.as_str(), &mut summary.unapplied_results),
    ] {
        let mut statement = db.prepare(sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            ensure!(Instant::now() < deadline, "Workspace review timed out.");
            if kind=="result" && crate::delivery::dependencies::recorded(db,&row.get::<_,String>(0)?)? {
                continue;
            }
            *total += 1;
            summary.items.push(Item {
                kind,
                id: Some(row.get(0)?),
                state: Some(row.get(1)?),
                task_id: row.get(2)?,
                title: row.get(3)?,
                ..Item::default()
            })?;
        }
    }
    read_workspaces(db, paths, deadline, &mut summary)?;
    let mut sessions = db.prepare(
        "SELECT id,transcript_epoch FROM sessions WHERE status='exited'
         AND length(id)=36 AND length(transcript_epoch)=36 ORDER BY id LIMIT 32",
    )?;
    for row in sessions.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
        summary.sessions.push(row?);
    }
    let mut exports = db.prepare(
        "SELECT DISTINCT session_id,transcript_epoch,export_hash FROM history_pane_views
         WHERE length(session_id)=36 AND length(transcript_epoch)=36 AND length(export_hash)=64
         ORDER BY session_id,transcript_epoch,export_hash LIMIT 32",
    )?;
    for row in exports.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))? {
        summary.exports.push(row?);
    }
    let mut projects = db.prepare("SELECT repository_path FROM projects ORDER BY id LIMIT 257")?;
    let mut rows = projects.query([])?;
    while let Some(row) = rows.next()? {
        summary
            .project_roots
            .push(PathBuf::from(row.get::<_, String>(0)?));
    }
    Ok(summary)
}

fn read_tasks(db: &Connection, deadline: Instant, summary: &mut Summary) -> Result<()> {
    let mut tasks = db.prepare(
        "SELECT t.id,t.title,t.lifecycle,t.version,
            (t.lifecycle IN ('in_progress','validation','awaiting_review')
              AND NOT EXISTS(SELECT 1 FROM parked_claims WHERE task_id=t.id))
              OR EXISTS(SELECT 1 FROM occupied_claims c WHERE c.task_id=t.id) AS active,
            EXISTS(SELECT 1 FROM parked_claims WHERE task_id=t.id)
         FROM tasks t JOIN projects p ON p.id=t.project_id
         WHERE p.internal_purpose IS NULL AND t.archived_at IS NULL
         ORDER BY active DESC,t.id",
    )?;
    let mut rows = tasks.query([])?;
    while let Some(row) = rows.next()? {
        ensure!(Instant::now() < deadline, "Workspace review timed out.");
        let state: String = row.get(2)?;
        summary.tasks += 1;
        let active: bool = row.get(4)?;
        summary.active_tasks += u64::from(active);
        summary.queued_tasks += u64::from(matches!(state.as_str(), "ready" | "queued"));
        summary.draft_tasks += u64::from(matches!(state.as_str(), "backlog" | "draft"));
        summary.items.push(Item {
            kind: "task",
            active: Some(active),
            reason: row
                .get::<_, bool>(5)?
                .then_some("Parked. Keep the workspace, task branch and any pull request."),
            id: Some(row.get(0)?),
            title: Some(row.get(1)?),
            state: Some(state),
            version: Some(row.get(3)?),
            ..Item::default()
        })?;
    }
    Ok(())
}

// Accepted isolated results require the independent merge record checked above.
fn unapplied_sql(db: &Connection) -> Result<String> {
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    Ok(format!(
        "
    SELECT a.accepted_snapshot_id,'unapplied',t.id,t.title FROM attempts a
    JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
    LEFT JOIN task_workflow_selections sel ON sel.task_id=t.id
    LEFT JOIN workspaces w ON w.attempt_id=a.id
    WHERE a.status='done' AND {accepted} AND a.accepted_snapshot_id IS NOT NULL
      AND p.internal_purpose IS NULL AND COALESCE(sel.workspace_mode,'isolated_worktree')!='main_checkout'
      AND COALESCE(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')!='main_checkout'
    ORDER BY a.id"
    ))
}

fn read_workspaces(
    db: &Connection,
    paths: &InstancePaths,
    deadline: Instant,
    summary: &mut Summary,
) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT w.id,w.path,w.state,w.attempt_id,p.repository_path,t.id,p.repository_identity,
            w.repository_identity=p.repository_identity
            AND coalesce(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree'
            AND coalesce(json_extract(w.policy_json,'$.workspace_ownership'),'')!='borrowed_checkout'
            AND NOT EXISTS(SELECT 1 FROM projects other WHERE other.repository_path=w.path),
            (SELECT owner.branch || coalesce((
                SELECT ' · PR #' || json_extract(r.result_json,'$.number')
                FROM operation_receipts r WHERE r.actor_key=t.id AND r.operation_kind='pull_request_v5'
                  AND json_type(r.result_json,'$.number')='integer'
                ORDER BY r.rowid DESC LIMIT 1),'')
             FROM parked_claims parked JOIN task_branch_owners owner ON owner.attempt_id=parked.attempt_id
             WHERE parked.task_id=t.id)
         FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id ORDER BY w.id",
    )?;
    let mut rows = statement.query([])?;
    let managed = paths.artifacts.join("worktrees");
    while let Some(row) = rows.next()? {
        ensure!(Instant::now() < deadline, "Workspace review timed out.");
        summary.workspaces += 1;
        let path = PathBuf::from(row.get::<_, String>(1)?);
        let attempt: String = row.get(3)?;
        let original = PathBuf::from(row.get::<_, String>(4)?);
        let mut item = Item {
            kind: "workspace",
            id: Some(row.get(0)?),
            state: Some(row.get(2)?),
            task_id: Some(row.get(5)?),
            title: row.get(8)?,
            reason: Some("Keep this folder. AgentPane has not verified its ownership."),
            ..Item::default()
        };
        if path == original {
            item.reason = Some("This is the original project. Keep it.");
        } else if path.parent() == Some(&managed)
            && path.file_name() == Some(attempt.as_ref())
            && fs::canonicalize(&path).is_ok_and(|actual| actual == path)
        {
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                item.identity = Some(Identity::from(&metadata));
                item.bytes = folder_bytes(&path, deadline).ok();
                if item.title.is_some() {
                    item.reason =
                        Some("Keep this parked workspace, its branch and any pull request.");
                } else if row.get::<_, bool>(7)? && summary.managed.len() <= LIST_LIMIT {
                    summary.managed.push((path.clone(), original, row.get(6)?));
                }
            }
        }
        item.path = Some(path);
        summary.items.push(item)?;
    }
    Ok(())
}

// Report saved data, excluding transient runtime and diagnostic files.
pub(super) fn folder_bytes(root: &Path, deadline: Instant) -> Result<u64> {
    let mut pending = vec![root.to_owned()];
    let mut count = 0;
    let mut bytes = 0_u64;
    while let Some(directory) = pending.pop() {
        verify_metadata(&fs::symlink_metadata(&directory)?, true, false)?;
        for entry in fs::read_dir(&directory)? {
            count += 1;
            ensure!(
                count <= ENTRY_LIMIT && Instant::now() < deadline,
                "Folder size unavailable."
            );
            let entry = entry?;
            let path = entry.path();
            if (directory == root && (entry.file_name() == "run" || entry.file_name() == "logs"))
                || path == root.join("state/agentpane.sqlite3-shm")
                || path == root.join("state/agentpane.sqlite3-wal")
            {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                pending.push(path);
            } else {
                // Count each path's logical size without resolving a link's target.
                ensure!(
                    metadata.is_file() || metadata.file_type().is_symlink(),
                    "Unknown folder entry."
                );
                bytes = bytes
                    .checked_add(metadata.len())
                    .context("Folder size overflow.")?;
            }
        }
    }
    Ok(bytes)
}

pub(super) fn known_folders(
    instances: &Path,
    current: &Path,
    deadline: Instant,
) -> Result<Listing> {
    let mut list = Listing::default();
    if !instances.try_exists()? {
        return Ok(list);
    }
    for path in entries(instances, deadline)? {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if path == current
            || (name != "Default"
                && !uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name))
        {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        let private = verify_metadata(&metadata, true, true).is_ok();
        list.push(Item {
            kind: "folder",
            identity: private.then(|| Identity::from(&metadata)),
            bytes: if private {
                folder_bytes(&path, deadline).ok()
            } else {
                None
            },
            reason: (!private).then_some("AgentPane cannot verify this folder. Keep it."),
            path: Some(path),
            ..Item::default()
        })?;
    }
    Ok(list)
}

fn entries(directory: &Path, deadline: Instant) -> Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        ensure!(
            paths.len() < 4096 && Instant::now() < deadline,
            "Folder listing incomplete."
        );
        paths.insert(entry?.path());
    }
    Ok(paths)
}

#[derive(Default, Serialize)]
pub(super) struct Backups {
    pub backup_directories: Listing,
    pub backups: Listing,
}

pub(super) fn backups(home: &Path, paths: &InstancePaths, deadline: Instant) -> Result<Backups> {
    let mut found = Backups::default();
    let mut roots = BTreeSet::from([crate::database::default_backup_root(paths)?]);
    if recorded_destinations(paths, &mut roots, deadline).is_err()
        || ownership::backup_directories(home, paths, &mut roots, deadline).is_err()
    {
        found.backup_directories.incomplete();
        found.backups.incomplete();
    }
    let source = crate::database::backup_source_instance(paths)?;
    for root in roots {
        if !root.is_absolute() || root.starts_with(&paths.root) || paths.root.starts_with(&root) {
            found.backup_directories.incomplete();
            found.backups.incomplete();
            continue;
        }
        let mut item = Item {
            kind: "backup_directory",
            path: Some(root.clone()),
            ..Item::default()
        };
        let snapshots = match fs::symlink_metadata(&root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                item.state = Some("missing".into());
                found.backup_directories.push(item)?;
                continue;
            }
            Ok(metadata)
                if verify_metadata(&metadata, true, true).is_ok()
                    && fs::canonicalize(&root).is_ok_and(|actual| actual == root) =>
            {
                item.identity = Some(Identity::from(&metadata));
                entries(&root, deadline)
            }
            _ => Err(anyhow!("Cannot verify this backup directory.")),
        };
        let Ok(snapshots) = snapshots else {
            item.reason = Some("Cannot inspect this backup location. Keep it.");
            found.backups.incomplete();
            found.backup_directories.push(item)?;
            continue;
        };
        item.state = Some("inspected".into());
        found.backup_directories.push(item)?;
        for path in snapshots {
            ensure!(Instant::now() < deadline, "Workspace review timed out.");
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                found.backups.incomplete();
                continue;
            };
            let named_snapshot = name
                .split_once('-')
                .is_some_and(|(time, id)| time.ends_with('Z') && uuid::Uuid::parse_str(id).is_ok());
            if !named_snapshot
                && !(fs::symlink_metadata(&path)
                    .is_ok_and(|metadata| verify_metadata(&metadata, true, true).is_ok())
                    && path.join("manifest.json").try_exists()?)
            {
                continue;
            }
            let mut snapshot = Item {
                kind: "backup",
                path: Some(path.clone()),
                reason: Some("The backup's origin is unknown. Keep it."),
                ..Item::default()
            };
            if let Err(error) = inspect_backup(&path, &source, &mut snapshot) {
                if ownership::incomplete_inventory(&error) {
                    found.backups.incomplete();
                }
                snapshot.state = Some("unavailable".into());
            }
            found.backups.push(snapshot)?;
        }
    }
    Ok(found)
}

fn inspect_backup(path: &Path, source: &str, item: &mut Item) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    verify_metadata(&metadata, true, true)?;
    item.identity = Some(Identity::from(&metadata));
    let manifest = path.join("manifest.json");
    let manifest_metadata = fs::symlink_metadata(&manifest)?;
    verify_metadata(&manifest_metadata, false, true)?;
    ensure!(
        manifest_metadata.len() <= RECORD_LIMIT,
        ownership::InventoryLimit
    );
    let db = fs::symlink_metadata(path.join("database.sqlite3"))?;
    verify_metadata(&db, false, true)?;
    ensure!(
        db.nlink() == 1 && manifest_metadata.nlink() == 1,
        "Linked backup."
    );
    let data = read_optional(&manifest, RECORD_LIMIT)?.context("Missing backup manifest.")?;
    item.bytes = db.len().checked_add(data.len() as u64);
    item.manifest_sha256 = Some(hash(&data));
    if crate::database::backup_matches_source(&data, source, db.len())? {
        item.state = Some("recorded".into());
        item.reason =
            Some("The manifest names this workspace. Keep the backup until ownership is verified.");
    } else {
        item.state = Some("unverified".into());
    }
    Ok(())
}

// v1 has no complete backup registry. Only follow recorded backup destinations,
// never arbitrary paths in event messages or a search of the home directory.
fn recorded_destinations(
    paths: &InstancePaths,
    roots: &mut BTreeSet<PathBuf>,
    deadline: Instant,
) -> Result<()> {
    if !paths.logs.try_exists()? {
        return Ok(());
    }
    verify_metadata(&fs::symlink_metadata(&paths.logs)?, true, true)?;
    for path in entries(&paths.logs, deadline)? {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        if name != "agentpane.jsonl"
            && !(name.starts_with("agentpane-") && name.ends_with(".jsonl"))
        {
            continue;
        }
        ensure!(
            fs::symlink_metadata(&path)?.nlink() == 1,
            "Linked diagnostic file."
        );
        let bytes = read_owned_optional(&path, 11 * 1024 * 1024, false)?
            .context("Backup history changed during review.")?;
        for line in bytes.split(|b| *b == b'\n') {
            ensure!(Instant::now() < deadline, "Workspace review timed out.");
            if !line
                .windows(b"database_backup".len())
                .any(|w| w == b"database_backup")
            {
                continue;
            }
            let event: serde_json::Value = serde_json::from_slice(line)?;
            if event["component"] != "database_backup" || event["schema"] != 1 {
                continue;
            }
            let detail = &event["detail"];
            let directory = match event["event_code"].as_str() {
                Some("backup.configuration" | "backup.started") => {
                    detail["destination"].as_str().map(Path::new)
                }
                Some("backup.finished") => detail["snapshot"]["backup"]
                    .as_str()
                    .and_then(|s| Path::new(s).parent()),
                _ => None,
            };
            if let Some(directory) = directory {
                ensure!(roots.len() < 128, "Too many backup destinations.");
                roots.insert(directory.to_owned());
            }
        }
    }
    Ok(())
}
