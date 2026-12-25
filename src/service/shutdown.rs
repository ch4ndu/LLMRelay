use super::reset_state::{physical_database, Database, Identity};
use super::*;
use crate::operations::Application;
use anyhow::ensure;

const CLOSE_LIMIT: Duration = Duration::from_secs(8);
// This version certifies check descendants and external attachments, independently of SQLite.
pub(super) const CLOSE_VERSION: u8 = 2;

pub(super) fn directory(home: &Path) -> PathBuf {
    home.join("Library/Application Support/AgentPane/Recovery")
}

pub(super) fn record(home: &Path, paths: &InstancePaths, name: &str) -> Result<PathBuf> {
    let directory = directory(home);
    ensure!(
        !directory.starts_with(&paths.root) && !paths.root.starts_with(&directory),
        "Recovery records must be outside the workspace."
    );
    Ok(directory.join(paths.root_key()).join(name))
}

pub(super) fn read<T: serde::de::DeserializeOwned>(home: &Path, path: &Path) -> Result<Option<T>> {
    let parent = path.parent().context("Missing recovery directory.")?;
    reset::check_chain(home, parent)?;
    if !parent.try_exists()? {
        return Ok(None);
    }
    verify_metadata(&fs::symlink_metadata(parent)?, true, true)?;
    let Some(bytes) = read_optional(path, 4 * 1024 * 1024)? else {
        return Ok(None);
    };
    ensure!(
        fs::symlink_metadata(path)?.nlink() == 1,
        "Linked recovery record."
    );
    Ok(Some(
        serde_json::from_slice(&bytes).context("Damaged workspace recovery record.")?,
    ))
}

pub(super) fn save<T: Serialize + serde::de::DeserializeOwned>(
    home: &Path,
    path: &Path,
    value: &T,
) -> Result<()> {
    let parent = path.parent().context("Missing recovery directory.")?;
    create_owned_directories(home, parent)?;
    read::<T>(home, path)?;
    let bytes = serde_json::to_vec(value)?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "Workspace recovery record is too large."
    );
    crate::config::atomic_write_mode(path, &bytes, Some(0o600))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Observation {
    pub version: u8,
    pub root: PathBuf,
    pub folder: Identity,
    pub database: Identity,
    pub created: bool,
    pub boot_id: String,
    pub generation: Option<String>,
    pub installed: bool,
    system_boot: String,
    pid: u32,
    start: String,
    pub nonce: String,
    pub stopped: Option<String>,
    pub seal: Option<String>,
    pub schema: Option<u32>,
    pub ownership_sha256: Option<String>,
}

impl Observation {
    pub(super) fn verified_close(&self) -> bool {
        self.version == CLOSE_VERSION
            && self.stopped.is_some()
            && self.seal.is_some()
            && matches!(self.schema, Some(1..=6))
    }

    pub fn owner_exited(&self, live: &[(u32, i32, String)]) -> bool {
        !live.iter().any(|(pid, _, start)| {
            *pid == self.pid && start.split_whitespace().eq(self.start.split_whitespace())
        })
    }
}

pub(crate) struct Activation {
    home: PathBuf,
    observation: Observation,
}

pub(crate) fn preflight(paths: &InstancePaths) -> Result<()> {
    ensure!(
        reset_state::stamp(&paths.state.join("agenticjira.sqlite3"))?.is_none(),
        "The workspace contains an older database. Choose a fresh folder."
    );
    if reset_state::stamp(&paths.database)?.is_some() {
        verify_metadata(&fs::symlink_metadata(&paths.state)?, true, true)?;
        let (version, application) = reset_state::startup_schema(paths)?;
        crate::store::require_schema_version(version.into(), application.into())?;
    } else {
        ensure!(
            !paths.instance_file.try_exists()?
                && reset_state::stamp(&paths.database.with_extension("sqlite3-wal"))?.is_none()
                && reset_state::stamp(&paths.database.with_extension("sqlite3-shm"))?.is_none()
                && reset_state::stamp(&paths.database.with_extension("sqlite3-journal"))?.is_none(),
            "The previous workspace database is missing. Choose a fresh folder."
        );
    }
    Ok(())
}

pub(super) fn observation(home: &Path, paths: &InstancePaths) -> Result<Option<Observation>> {
    let value: Option<Observation> = read(home, &record(home, paths, "host.json")?)?;
    if let Some(value) = &value {
        ensure!(
            matches!(value.version, 1 | CLOSE_VERSION)
                && value.root == paths.root
                && uuid::Uuid::parse_str(&value.nonce).is_ok()
                && uuid::Uuid::parse_str(&value.boot_id).is_ok()
                && value.seal.is_some() == value.stopped.is_some()
                && value.schema.is_some() == value.stopped.is_some(),
            "The saved shutdown record does not belong to this workspace."
        );
    }
    Ok(value)
}

pub(crate) fn activate(
    home: &Path,
    paths: &InstancePaths,
    boot_id: &str,
    generation: Option<String>,
    new_database: bool,
) -> Result<Activation> {
    let old = observation(home, paths)?;
    let folder = Identity::from(&fs::symlink_metadata(&paths.root)?);
    let database = Identity::from(&fs::symlink_metadata(&paths.database)?);
    let installed = generation.is_some();
    let layout = Layout::in_home(paths, home.to_owned(), fs::metadata(home)?.uid());
    let current = layout.read_manifest()?.map(|m| m.generation);
    ensure!(
        !installed || generation == current,
        "The installed service changed during startup."
    );
    let pid = std::process::id();
    let observation = Observation {
        version: CLOSE_VERSION,
        root: paths.root.clone(),
        folder,
        database,
        installed,
        generation: current,
        created: new_database
            || (old.is_none() && ownership::initialized_here(home, paths, folder, database))
            || old.is_some_and(|o| o.created && o.folder == folder && o.database == database),
        boot_id: boot_id.to_owned(),
        system_boot: crate::supervisor::system_boot_identity()?,
        pid,
        start: crate::supervisor::native_start_marker(pid)?,
        nonce: uuid::Uuid::new_v4().to_string(),
        stopped: None,
        seal: None,
        schema: None,
        ownership_sha256: None,
    };
    save(home, &record(home, paths, "host.json")?, &observation)?;
    Ok(Activation {
        home: home.to_owned(),
        observation,
    })
}

pub(super) fn verify(
    home: &Path,
    paths: &InstancePaths,
    db: &Database,
    generation: Option<&str>,
    active: bool,
) -> Result<Observation> {
    let evidence = observation(home, paths)?
        .context("No verified shutdown. Start and quit a compatible version first.")?;
    let data = read_owned_optional(&paths.instance_file, RECORD_LIMIT, false)?
        .context("Missing service record.")?;
    ensure!(
        fs::symlink_metadata(&paths.instance_file)?.nlink() == 1,
        "Linked service record."
    );
    let host: crate::server::InstanceRecord = serde_json::from_slice(&data)?;
    ensure!(
        host.data_dir == paths.root
            && host.control_socket == paths.control_socket
            && host.role_socket == paths.role_socket
            && host.boot_id == evidence.boot_id
            && host.pid == evidence.pid
            && evidence.generation.as_deref() == generation
            && evidence.folder == Identity::from(&fs::symlink_metadata(&paths.root)?)
            && Some(evidence.database) == db.identity
            && evidence.system_boot == crate::supervisor::system_boot_identity()?,
        "The service launch, storage or system boot changed. Use a compatible shutdown."
    );
    if active {
        ensure!(
            evidence.version == CLOSE_VERSION
                && host.status == "running"
                && evidence.stopped.is_none()
                && crate::supervisor::native_start_marker(host.pid)? == evidence.start,
            "The running service has no matching launch evidence."
        );
    } else {
        ensure!(
            evidence.verified_close()
                && host.status == "stopped"
                && evidence.stopped == Some(hash(&data))
                && evidence.seal == db.seal
                && matches!(
                    (db.state, db.schema),
                    ("compatible", Some(6)) | ("incompatible", Some(1..=5))
                )
                && evidence.schema == db.schema,
            "The saved shutdown no longer matches this database. Quit a compatible version first."
        );
    }
    Ok(evidence)
}

pub(crate) fn request_drain(
    app: &Application,
    key: &str,
    boot: &str,
    generation: Option<&str>,
    revision: Option<u64>,
    operation_id: uuid::Uuid,
) -> Result<()> {
    ensure!(
        app.paths.root_key() == key && app.service_boot_id() == boot,
        "The service restarted."
    );
    let layout = Layout::new(&app.paths)?;
    let _lifecycle = layout.lock()?;
    reset::authorize_drain(&layout.home, &app.paths, boot, operation_id)?;
    let manifest = layout.read_manifest()?;
    ensure!(
        !layout.pending.try_exists()?
            && manifest.as_ref().map(|m| m.generation.as_str()) == generation
            && manifest.as_ref().map(|m| m.revision) == revision
            && layout.recorded_incarnation()?.as_deref() == Some(boot),
        "The service installation changed before shutdown."
    );
    let evidence = observation(&layout.home, &app.paths)?.context("No bound service launch.")?;
    ensure!(
        evidence.version == CLOSE_VERSION
            && evidence.boot_id == boot
            && evidence.stopped.is_none()
            && evidence.generation.as_deref() == generation
            && evidence.pid == std::process::id(),
        "The service launch changed before shutdown."
    );
    if let Some(mut manifest) = manifest {
        ensure!(
            manifest.login_pending.is_none(),
            "Finish login changes first."
        );
        layout.set_desired_running(&mut manifest, false)?;
    }
    app.request_drain();
    Ok(())
}

pub(super) fn check_children(
    store: &Store,
    live: &[(u32, i32, String)],
    system_boot: &str,
) -> Result<()> {
    let db = store.lock()?;
    crate::chat::require_closed(&db)?;
    crate::workspace::setup::require_settled(&db)?;
    let uncertain: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE status NOT IN ('exited','launch_failed')
            OR (status='exited' AND (coalesce(json_extract(exit_json,'$.process_group_quiescent'),0)!=1
                OR capture_state!='complete' OR capture_error IS NOT NULL
                OR (coalesce(json_extract(exit_json,'$.delivery'),'')!='proven_nondelivery' AND NOT EXISTS(
                    SELECT 1 FROM session_processes p WHERE p.session_id=sessions.id))))
            OR coalesce(json_extract(exit_json,'$.capture_incomplete'),0)!=0
            OR coalesce(json_extract(exit_json,'$.descendants_remained_after_kill'),0)!=0)
         OR EXISTS(SELECT 1 FROM check_runs WHERE status IN ('running','launch_reserved','launch_ambiguous','recovery_required')
            OR coalesce(json_extract(evidence_json,'$.capture_incomplete'),0)!=0
            OR coalesce(json_extract(evidence_json,'$.descendants_remained_after_kill'),0)!=0
            OR (recovery_root_pid IS NOT NULL AND NOT EXISTS(
                SELECT 1 FROM check_processes p WHERE p.check_id=check_runs.id)))
         OR EXISTS(SELECT 1 FROM occupied_claims)
         OR EXISTS(SELECT 1 FROM launch_permits WHERE state='issued')
         OR EXISTS(SELECT 1 FROM trip_setup_permits WHERE state='issued')
         OR EXISTS(SELECT 1 FROM delivery_holds)
         OR EXISTS(SELECT 1 FROM permission_requests WHERE state='pending' OR delivery_state IN ('reserved','unknown'))
         OR EXISTS(SELECT 1 FROM resume_invocations WHERE state NOT IN ('exited','proven_nondelivery'))
         OR EXISTS(SELECT 1 FROM provider_validation_invocations WHERE state IN ('pending','reserved','running','delivery_unknown','cancel_requested'))
         OR EXISTS(SELECT 1 FROM input_leases WHERE revoked_at IS NULL AND coalesce(julianday(expires_at)>=julianday('now'),1))
         OR EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE state IN ('opening','open','unknown'))
         OR EXISTS(SELECT 1 FROM cmux_session_surfaces WHERE attachment_state IN ('pending','live') OR surface_state IN ('open','opening','unknown'))
         OR EXISTS(SELECT 1 FROM cmux_attachment_routes WHERE attachment_state IN ('pending','live') OR surface_state IN ('open','opening','unknown'))",
        [], |row| row.get(0),
    )?;
    ensure!(
        !uncertain && !unverified_retirement(&db)?,
        "Unresolved launches, work or external attachments remain."
    );
    let mut statement = db.prepare(
        "SELECT pid,process_group_id,native_start_marker,NULL FROM session_processes
         UNION ALL SELECT p.pid,p.process_group_id,p.native_start_marker,c.launch_boot_identity
         FROM check_processes p LEFT JOIN check_runs c ON c.id=p.check_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let pid: u32 = row.get(0)?;
        let group: i32 = row.get(1)?;
        let start: String = row.get(2)?;
        let boot: Option<String> = row.get(3)?;
        if boot.is_some_and(|b| crate::supervisor::boot_identity_proves_reboot(&b, system_boot)) {
            continue;
        }
        ensure!(
            pid > 0
                && group > 0
                && !start.trim().is_empty()
                && !live.iter().any(|(p, g, marker)| *g == group
                    || (*p == pid && marker.split_whitespace().eq(start.split_whitespace()))),
            "A recorded child or process group may still be running."
        );
    }
    let mut parked = db.prepare("SELECT task_id FROM parked_claims")?;
    for task in parked.query_map([], |row| row.get::<_, String>(0))? {
        crate::workflow::end::cleanup_evidence(&db, &task?)?;
    }
    check_births(&db, system_boot, true)
}

// Retiring an old presentation on startup does not observe its external exit.
pub(super) fn unverified_retirement(db: &rusqlite::Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events
            WHERE entity_kind='cmux_presentation' AND entity_id='prior_boots'
              AND event_code='cmux.prior_boot.retired')
         AND (EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE state='retired')
              OR EXISTS(SELECT 1 FROM cmux_session_surfaces WHERE surface_state='retired'))",
        [],
        |row| row.get(0),
    )?)
}

// Sampling a check's group and pipes cannot exclude a detached descendant.
// Only a verified reboot retires that risk for a delivered check.
pub(crate) fn verify_check_births(db: &rusqlite::Connection, system_boot: &str) -> Result<()> {
    check_births(db, system_boot, false)
}

pub(super) fn check_births(
    db: &rusqlite::Connection,
    system_boot: &str,
    keeping_parked: bool,
) -> Result<()> {
    let mut births = db.prepare(&format!(
        "SELECT launch_boot_identity,recovery_anchor_json FROM check_runs c WHERE NOT ({})
         AND NOT (?1 AND EXISTS(SELECT 1 FROM parked_claims p WHERE p.attempt_id=c.attempt_id))",
        crate::recovery::CHECK_UNSPAWNED
    ))?;
    let mut checks = births.query([keeping_parked])?;
    while let Some(row) = checks.next()? {
        let boot: Option<String> = row.get(0)?;
        let anchor: Option<String> = row.get(1)?;
        let anchor = anchor
            .as_deref()
            .map(serde_json::from_str::<crate::domain::ProcessGenerationAnchor>)
            .transpose()?;
        ensure!(
            boot.as_deref().is_some_and(|b| {
                crate::supervisor::boot_identity_proves_reboot(b, system_boot)
                    && anchor.as_ref().is_none_or(|a| a.boot_identity == b)
            }),
            "Check descendants cannot be ruled out. Verify the launch and restart the computer before resetting."
        );
    }
    Ok(())
}

pub(crate) fn finish(
    activation: Activation,
    app: Application,
    lock: &InstanceLock,
    stopped: &[u8],
) -> Result<()> {
    let deadline = Instant::now() + CLOSE_LIMIT;
    let paths = app.paths.clone();
    let status = app.drain_status()?;
    ensure!(
        status["draining"] == true
            && status["new_dispatch"] == false
            && status["quiescent"] == true
            && app.service_boot_id() == activation.observation.boot_id,
        "The service did not confirm shutdown."
    );
    crate::recovery::verify_installed_root_quiescent_before(&app.store, Some(deadline))?;
    check_children(
        &app.store,
        &crate::recovery::process_inventory()?,
        &activation.observation.system_boot,
    )?;
    let connection = Arc::downgrade(&app.store.connection);
    drop(app);
    ensure!(
        connection.upgrade().is_none(),
        "A worker still owns the database."
    );
    lock.validate(&paths)?;
    let Activation {
        home,
        observation: evidence,
    } = activation;
    close(&home, &paths, evidence, stopped, deadline)
}

pub(super) fn close(
    home: &Path,
    paths: &InstancePaths,
    mut evidence: Observation,
    stopped: &[u8],
    deadline: Instant,
) -> Result<()> {
    let host: crate::server::InstanceRecord = serde_json::from_slice(stopped)?;
    let db = physical_database(paths, deadline)?;
    let layout = Layout::in_home(paths, home.to_owned(), fs::metadata(home)?.uid());
    ensure!(
        evidence.version == CLOSE_VERSION
            && host.boot_id == evidence.boot_id
            && host.pid == evidence.pid
            && host.status == "stopped"
            && host.data_dir == paths.root
            && host.control_socket == paths.control_socket
            && host.role_socket == paths.role_socket
            && db.state == "compatible"
            && db.seal.is_some()
            && db.schema.map(i64::from) == Some(crate::store::CURRENT_SCHEMA_VERSION)
            && evidence.generation == layout.read_manifest()?.map(|m| m.generation)
            && db.identity == Some(evidence.database)
            && evidence.folder == Identity::from(&fs::symlink_metadata(&paths.root)?)
            && read_owned_optional(&paths.instance_file, RECORD_LIMIT, false)?.as_deref()
                == Some(stopped)
            && observation(home, paths)?.as_ref() == Some(&evidence)
            && Instant::now() < deadline,
        "The service or its database changed before shutdown completed."
    );
    evidence.stopped = Some(hash(stopped));
    evidence.ownership_sha256 = None;
    evidence.schema = db.schema;
    evidence.seal = db.seal;
    save(home, &record(home, paths, "host.json")?, &evidence)?;
    match ownership::capture(home, paths, &evidence, &host, deadline) {
        Ok(digest) => {
            evidence.ownership_sha256 = Some(digest);
            save(home, &record(home, paths, "host.json")?, &evidence)?;
        }
        Err(error) => {
            tracing::warn!(%error, "Ownership evidence unavailable. Retain this workspace.")
        }
    }
    Ok(())
}
