use crate::config::InstancePaths;
use crate::domain::{
    DecisionEvidenceState, DecisionOwner, DecisionPrerequisite, RestartCandidateResult,
};
use crate::store::{
    require_current_schema, Store, CURRENT_SCHEMA_VERSION, STATE_DATABASE_BUSY_TIMEOUT,
};
use crate::workspace::cleanup;
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use fs2::FileExt;
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const MANIFEST_SCHEMA: u32 = 1;
const JOURNAL_SCHEMA: u32 = 1;
const HOLD_ID: &str = "database-restore-hold";
const MAX_BACKUPS: usize = 10;
const MAX_BACKUP_AGE_DAYS: i64 = 30;
const MAX_BACKUP_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const ONLINE_COPY_LIMIT: Duration = Duration::from_secs(30 * 60);

#[cfg(test)]
thread_local! {
    static TEST_INTERRUPT_BACKUP_BEFORE_PUBLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_BACKUP_PUBLICATION_FAILURE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    static TEST_NO_CAPACITY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Debug, Default)]
pub(crate) struct BackupOptions {
    pub every_hours: Option<u16>,
    pub directory: Option<PathBuf>,
}

impl BackupOptions {
    pub(crate) fn resolve(&self, paths: &InstancePaths) -> Result<Option<(Duration, PathBuf)>> {
        let Some(hours) = self.every_hours else {
            if self.directory.is_some() {
                bail!("--backup-dir requires --backup-every-hours")
            }
            return Ok(None);
        };
        if !(1..=720).contains(&hours) {
            bail!("--backup-every-hours must be an integer from 1 through 720")
        }
        let destination = backup_root(paths, self.directory.as_deref())?;
        validate_backup_instance_overlap(paths, &destination)?;
        Ok(Some((
            Duration::from_secs(u64::from(hours) * 3600),
            destination,
        )))
    }
}

pub(crate) struct OnlineBackupControl {
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    #[cfg(test)]
    pub(crate) copy_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl OnlineBackupControl {
    pub(crate) fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cancelled,
            deadline: Instant::now() + ONLINE_COPY_LIMIT,
            #[cfg(test)]
            copy_hook: None,
        }
    }

    fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::SeqCst) {
            bail!("scheduled backup cancelled by service shutdown")
        }
        let now = Instant::now();
        #[cfg(test)]
        let now = if TEST_BACKUP_PUBLICATION_FAILURE.with(|failure| {
            if failure.get() == Some("deadline") {
                failure.set(None);
                true
            } else {
                false
            }
        }) {
            self.deadline
        } else {
            now
        };
        if now >= self.deadline {
            bail!("scheduled backup exceeded its 30-minute deadline")
        }
        Ok(())
    }
}

pub(crate) enum BackupPublication {
    Complete,
    DurabilityUnconfirmed(String),
    RetentionWarning(String),
}

pub(crate) struct PublishedBackup {
    pub(crate) snapshot: serde_json::Value,
    pub(crate) publication: BackupPublication,
}

impl PublishedBackup {
    fn require_complete(self) -> Result<serde_json::Value> {
        match self.publication {
            BackupPublication::Complete => Ok(self.snapshot),
            BackupPublication::DurabilityUnconfirmed(cause) => bail!(
                "verified backup renamed at {}; publication durability unconfirmed: {cause}",
                self.snapshot["backup"]
            ),
            BackupPublication::RetentionWarning(cause) => bail!(
                "durable verified backup at {}; retention incomplete: {cause}",
                self.snapshot["backup"]
            ),
        }
    }
}

struct CopiedBackup {
    operation_id: String,
    staging: PathBuf,
    published: PathBuf,
    target: Connection,
}

pub struct InstanceLock {
    file: File,
}

impl InstanceLock {
    pub(crate) fn validate(&self, paths: &InstancePaths) -> Result<()> {
        validate_lock_file(&self.file, &paths.lock_file)
    }

    pub fn acquire(paths: &InstancePaths) -> Result<Self> {
        Self::try_acquire(paths)?
            .with_context(|| format!("another AgentPane instance owns {}", paths.root.display()))
    }

    pub(crate) fn try_acquire(paths: &InstancePaths) -> Result<Option<Self>> {
        fs::create_dir_all(&paths.runtime)
            .with_context(|| format!("create runtime directory {}", paths.runtime.display()))?;
        private_directory(&paths.runtime)?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&paths.lock_file)
            .with_context(|| format!("open instance lock {}", paths.lock_file.display()))?;
        match file.try_lock_exclusive() {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error).context("acquire instance lock"),
        }
        validate_lock_file(&file, &paths.lock_file)?;
        Ok(Some(Self { file }))
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

fn validate_lock_file(file: &File, path: &Path) -> Result<()> {
    let descriptor = file
        .metadata()
        .with_context(|| format!("inspect instance lock descriptor {}", path.display()))?;
    let path_metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect instance lock path {}", path.display()))?;
    if !descriptor.is_file()
        || descriptor.uid() != unsafe { libc::geteuid() }
        || descriptor.mode() & 0o077 != 0
        || path_metadata.file_type().is_symlink()
        || path_metadata.dev() != descriptor.dev()
        || path_metadata.ino() != descriptor.ino()
    {
        bail!(
            "instance lock must be the current regular, owner-owned, private file: {}",
            path.display()
        )
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BackupManifest {
    schema: u32,
    operation_id: String,
    created_at: String,
    application_version: String,
    database_file: String,
    database_bytes: u64,
    database_sha256: String,
    sqlite_schema_version: i64,
    integrity_check: String,
    foreign_key_violations: u64,
    // Backups without a source identity are never pruned automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_instance: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum RestorePhase {
    Verified,
    Displacing,
    Installing,
    HoldPending,
    Completed,
    Releasing,
    Released,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JournalMove {
    source: PathBuf,
    quarantine: PathBuf,
    disposition: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
struct JournalFileBinding {
    path: PathBuf,
    device: u64,
    inode: u64,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum DisplacedInventory {
    Available {
        evidence: serde_json::Value,
        recorded_boot: Option<String>,
    },
    Unavailable {
        error: String,
        recorded_boot: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RestoreJournal {
    schema: u32,
    application_id: i64,
    operation_id: String,
    backup_manifest_sha256: String,
    backup_database_sha256: String,
    backup_database: PathBuf,
    staged_database: PathBuf,
    quarantine: PathBuf,
    phase: RestorePhase,
    moves: Vec<JournalMove>,
    staged_binding: JournalFileBinding,
    live_family_before: Vec<JournalFileBinding>,
    installed: bool,
    inventory: DisplacedInventory,
    release_evidence: Option<serde_json::Value>,
    created_at: String,
    updated_at: String,
}

pub fn inspect(paths: &InstancePaths) -> Result<serde_json::Value> {
    validate_live_database_family(paths)?;
    let store = Store::open_current_readonly(&paths.database)?;
    let connection = store.lock()?;
    let (sqlite_version, sqlite_source_id): (String, String) =
        connection.query_row("SELECT sqlite_version(), sqlite_source_id()", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let page_count: i64 = connection.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let journal_mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    Ok(serde_json::json!({
        "database":paths.database,
        "schema_version":CURRENT_SCHEMA_VERSION,
        "application_version":crate::VERSION,
        "sqlite_version":sqlite_version,
        "sqlite_source_id":sqlite_source_id,
        "page_count":page_count,
        "page_size":page_size,
        "bytes":page_count.saturating_mul(page_size),
        "journal_mode":journal_mode,
        "read_only":true,
    }))
}

pub fn check(paths: &InstancePaths) -> Result<serde_json::Value> {
    validate_live_database_family(paths)?;
    let store = Store::open_current_readonly(&paths.database)?;
    let connection = store.lock()?;
    let (integrity, foreign_keys) = sqlite_checks(&connection)?;
    if integrity != "ok" {
        bail!("database integrity check failed: {integrity}")
    }
    if foreign_keys != 0 {
        bail!("database foreign-key check found {foreign_keys} violation(s)")
    }
    Ok(serde_json::json!({
        "database":paths.database,
        "schema_version":CURRENT_SCHEMA_VERSION,
        "integrity":"ok",
        "foreign_key_violations":0,
        "read_only":true,
    }))
}

pub(crate) fn open_service_locked(paths: &InstancePaths, lock: &InstanceLock) -> Result<Store> {
    validate_lock_file(&lock.file, &paths.lock_file)?;
    validate_live_database_family(paths)?;
    Store::open_service(&paths.database)
}

pub fn backup(paths: &InstancePaths, configured: Option<&Path>) -> Result<serde_json::Value> {
    validate_live_database_family(paths)?;
    crate::store::reject_incompatible_header(&paths.database)?;
    paths.create()?;
    let _lock = InstanceLock::acquire(paths)?;
    recover_interrupted_restore_locked(paths)?;
    let destination = backup_root(paths, configured)?;
    crate::delivery::reconcile::require_settled(paths)?;
    validate_live_database_family(paths)?;
    validate_backup_destination(paths, &destination)?;
    let source_instance = backup_source_instance(paths)?;
    let source = Store::open_current_readonly(&paths.database)?;
    let connection = source.lock()?;
    let transaction = connection.unchecked_transaction()?;
    require_current_schema(&transaction)?;
    crate::chat::require_closed(&transaction)?;
    let backup_budget = source_backup_budget(paths, &transaction)?;
    require_capacity(&destination, backup_budget).context("backup destination capacity")?;
    create_private_directory(&destination)?;
    let copied = copy_backup_locked(&destination, &transaction, None)?;
    drop(transaction);
    drop(connection);
    drop(source);
    let backup = finalize_backup(&destination, copied, &source_instance, None)?;
    crate::service::ownership::remember_backup(paths, &backup.snapshot);
    backup.require_complete()
}

pub(crate) fn validate_online_backup_destination(
    paths: &InstancePaths,
    lock: &InstanceLock,
    destination: &Path,
) -> Result<()> {
    validate_lock_file(&lock.file, &paths.lock_file)?;
    let resolved = resolve_missing(destination)?;
    validate_backup_destination(paths, &resolved)?;
    if destination.exists() {
        private_directory(destination)?;
    }
    Ok(())
}

pub(crate) fn backup_online(
    paths: &InstancePaths,
    lock: Arc<InstanceLock>,
    destination: &Path,
    control: &OnlineBackupControl,
) -> Result<PublishedBackup> {
    control.check()?;
    validate_online_backup_destination(paths, &lock, destination)?;
    let _delivery = crate::snapshot::comparison::delivery::acquire(&paths.artifacts)?;
    crate::delivery::reconcile::require_settled(paths)?;
    validate_live_database_family(paths)?;
    let source_instance = backup_source_instance(paths)?;
    let source = Store::open_current_readonly(&paths.database)?;
    let connection = source.lock()?;
    let transaction = connection.unchecked_transaction()?;
    // This read, rather than BEGIN alone, pins the committed WAL snapshot.
    require_current_schema(&transaction)?;
    #[cfg(test)]
    if let Some(hook) = &control.copy_hook {
        hook();
    }
    control.check()?;
    let budget = source_backup_budget(paths, &transaction)?;
    require_capacity(destination, budget).context("backup destination capacity")?;
    create_private_directory(destination)?;
    let copied = copy_backup_locked(destination, &transaction, Some(control))?;
    drop(transaction);
    drop(connection);
    drop(source);
    let backup = finalize_backup(destination, copied, &source_instance, Some(control))?;
    crate::service::ownership::remember_backup(paths, &backup.snapshot);
    Ok(backup)
}

// The canonical instance root, not a database or boot identity, defines the
// retention domain so restarts and restores keep it while relocations start anew.
pub(crate) fn backup_source_instance(paths: &InstancePaths) -> Result<String> {
    let root = resolve_missing(&paths.root).context("resolve canonical instance root")?;
    let mut digest = Sha256::new();
    digest.update(b"agentpane-backup-source-instance-v1\0");
    digest.update(root.as_os_str().as_bytes());
    Ok(hex::encode(digest.finalize()))
}

fn copy_backup_locked(
    destination: &Path,
    source: &Connection,
    control: Option<&OnlineBackupControl>,
) -> Result<CopiedBackup> {
    crate::operations::Application::require_mobile_settled(source, None)?;
    crate::chat::require_closed(source)?;
    crate::workspace::setup::require_settled(source)?;
    let operation_id = uuid::Uuid::new_v4().to_string();
    let staging = destination.join(format!(".{operation_id}.staging"));
    let published = destination.join(format!(
        "{}-{operation_id}",
        Utc::now().format("%Y%m%dT%H%M%SZ")
    ));
    let target = (|| -> Result<Connection> {
        create_private_directory(&staging)?;
        let database = staging.join("database.sqlite3");
        let mut target = Connection::open(&database)
            .with_context(|| format!("create backup database {}", database.display()))?;
        set_private_file(&database)?;
        let backup = Backup::new(source, &mut target)?;
        if let Some(control) = control {
            loop {
                control.check()?;
                match backup.step(128)? {
                    StepResult::Done => break,
                    StepResult::More | StepResult::Busy | StepResult::Locked => {}
                    _ => bail!("unexpected SQLite backup step outcome"),
                }
                #[cfg(test)]
                if let Some(hook) = &control.copy_hook {
                    hook();
                }
                control.check()?;
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            backup.run_to_completion(128, Duration::from_millis(5), None)?;
        }
        drop(backup);
        Ok(target)
    })()
    .with_context(|| {
        format!(
            "unpublished backup {operation_id}; inspect preserved staging at {}",
            staging.display()
        )
    })?;
    Ok(CopiedBackup {
        operation_id,
        staging,
        published,
        target,
    })
}

fn finalize_backup(
    destination: &Path,
    copied: CopiedBackup,
    source_instance: &str,
    control: Option<&OnlineBackupControl>,
) -> Result<PublishedBackup> {
    let CopiedBackup {
        operation_id,
        staging,
        published,
        target,
    } = copied;
    let database = staging.join("database.sqlite3");
    let check_control = || -> Result<()> {
        if let Some(control) = control {
            control.check()?;
        }
        Ok(())
    };
    let manifest = (|| -> Result<BackupManifest> {
        check_control()?;
        target.pragma_update(None, "query_only", "ON")?;
        require_current_schema(&target)?;
        let (integrity, foreign_keys) = sqlite_checks(&target)?;
        if integrity != "ok" || foreign_keys != 0 {
            bail!(
                "backup verification failed: integrity={integrity}, foreign_key_violations={foreign_keys}"
            )
        }
        drop(target);
        check_control()?;
        set_private_file(&database)?;
        sync_file(&database)?;
        let database_bytes = fs::metadata(&database)?.len();
        let database_sha256 = sha256_file(&database)?;
        check_control()?;
        let manifest = BackupManifest {
            schema: MANIFEST_SCHEMA,
            operation_id: operation_id.clone(),
            created_at: Utc::now().to_rfc3339(),
            application_version: crate::VERSION.to_owned(),
            database_file: "database.sqlite3".to_owned(),
            database_bytes,
            database_sha256,
            sqlite_schema_version: CURRENT_SCHEMA_VERSION,
            integrity_check: integrity,
            foreign_key_violations: foreign_keys,
            source_instance: Some(source_instance.to_owned()),
        };
        write_private_json(&staging.join("manifest.json"), &manifest)?;
        sync_directory(&staging)?;
        verify(&staging).context("reread staged backup before publication")?;
        check_control()?;
        #[cfg(test)]
        if TEST_INTERRUPT_BACKUP_BEFORE_PUBLISH.with(|armed| armed.replace(false)) {
            bail!("injected interruption before backup publication")
        }
        fs::rename(&staging, &published)
            .with_context(|| format!("publish backup {}", published.display()))?;
        Ok(manifest)
    })()
    .with_context(|| {
        format!(
            "unpublished backup {operation_id}; staging preserved at {}",
            staging.display()
        )
    })?;
    // After rename, cancellation must not discard the observed snapshot.
    let durability = (|| -> Result<()> {
        #[cfg(test)]
        if TEST_BACKUP_PUBLICATION_FAILURE.with(|failure| failure.get() == Some("sync")) {
            TEST_BACKUP_PUBLICATION_FAILURE.with(|failure| failure.set(None));
            bail!("injected post-rename directory sync failure")
        }
        sync_directory(destination)
    })();
    let publication = match durability {
        Err(error) => BackupPublication::DurabilityUnconfirmed(format!("{error:#}")),
        Ok(()) => {
            let retention = (|| -> Result<()> {
                #[cfg(test)]
                if TEST_BACKUP_PUBLICATION_FAILURE
                    .with(|failure| failure.get() == Some("retention"))
                {
                    TEST_BACKUP_PUBLICATION_FAILURE.with(|failure| failure.set(None));
                    bail!("injected retention failure")
                }
                prune_backups(destination, &published, source_instance, control)
            })();
            match retention {
                Ok(()) => BackupPublication::Complete,
                Err(error) => BackupPublication::RetentionWarning(format!("{error:#}")),
            }
        }
    };
    Ok(PublishedBackup {
        snapshot: serde_json::json!({
            "operation_id":operation_id,
            "backup":published,
            "database_bytes":manifest.database_bytes,
            "database_sha256":manifest.database_sha256,
            "verified":true,
        }),
        publication,
    })
}

pub fn verify(backup: &Path) -> Result<serde_json::Value> {
    let (manifest_path, manifest, database) = load_manifest(backup)?;
    validate_private_backup(&manifest_path, &database)?;
    let actual_bytes = fs::metadata(&database)?.len();
    if actual_bytes != manifest.database_bytes {
        bail!(
            "backup length mismatch: manifest={}, actual={actual_bytes}",
            manifest.database_bytes
        )
    }
    let actual_hash = sha256_file(&database)?;
    if actual_hash != manifest.database_sha256 {
        bail!("backup SHA-256 mismatch")
    }
    let connection = open_sqlite_for_verification(&database)?;
    connection.pragma_update(None, "query_only", "ON")?;
    require_current_schema(&connection)?;
    crate::chat::require_closed(&connection)?;
    let (integrity, foreign_keys) = sqlite_checks(&connection)?;
    if integrity != "ok" || foreign_keys != 0 {
        bail!(
            "backup SQLite verification failed: integrity={integrity}, foreign_key_violations={foreign_keys}"
        )
    }
    Ok(serde_json::json!({
        "backup":manifest_path.parent(),
        "operation_id":manifest.operation_id,
        "database_bytes":actual_bytes,
        "database_sha256":actual_hash,
        "schema_version":manifest.sqlite_schema_version,
        "integrity":"ok",
        "foreign_key_violations":0,
        "authenticity":"not_claimed",
        "verified":true,
    }))
}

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

fn pause_restored_tasks(db: &Connection, now: &str, release: bool) -> Result<()> {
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

fn open_displaced_readonly(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open displaced database read-only {}", path.display()))?;
    connection.busy_timeout(STATE_DATABASE_BUSY_TIMEOUT)?;
    connection.pragma_update(None, "query_only", "ON")?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    // SQLite opens lazily; this read separates unreadable data from incompatible inventory SQL.
    connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?;
    Ok(connection)
}

fn displaced_data_is_unreadable(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::SqliteFailure(failure, _))
            if matches!(failure.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
                | rusqlite::ErrorCode::SystemIoFailure | rusqlite::ErrorCode::CannotOpen
                | rusqlite::ErrorCode::PermissionDenied)
    )
}

fn displaced_inventory(paths: &InstancePaths) -> Result<DisplacedInventory> {
    if !paths.database.exists() {
        return Ok(DisplacedInventory::Available {
            evidence: serde_json::json!({
                "database":"absent",
                "sessions":[],
                "checks":[],
                "claims":[],
                "worktrees":[],
                "cmux":[],
                "cmux_workspaces":[],
            }),
            recorded_boot: None,
        });
    }
    let connection = match open_displaced_readonly(&paths.database) {
        Ok(connection) => connection,
        Err(error) if displaced_data_is_unreadable(&error) => {
            let recorded_boot = crate::supervisor::system_boot_identity().context(
                "displaced database is unreadable and a valid OS boot identity could not be recorded before displacement",
            )?;
            return Ok(DisplacedInventory::Unavailable {
                error: format!("{error:#}"),
                recorded_boot,
            });
        }
        Err(error) => return Err(error).context("read displaced database before restore"),
    };
    require_current_schema(&connection)?;
    Ok(DisplacedInventory::Available {
        evidence: capture_inventory(&connection)
            .context("capture inventory from readable displaced database")?,
        recorded_boot: crate::supervisor::system_boot_identity().ok(),
    })
}

fn capture_inventory(connection: &Connection) -> Result<serde_json::Value> {
    crate::chat::require_closed(connection)?;
    let sessions = collect_json_rows(
        connection,
        "SELECT json_object('kind','session','id',s.id,'status',s.status,
            'process_identity',s.process_identity_json,
            'recovery_process_group_id',s.recovery_process_group_id,
            'recovery_anchor',s.recovery_anchor_json,'launch_boot_identity',s.launch_boot_identity,
            'native_session_id',s.native_session_id,
            'recorded_processes',json((SELECT json_group_array(json_array(pid,native_start_marker,process_group_id))
              FROM session_processes WHERE session_id=s.id)))
         FROM sessions s
         WHERE s.status IN ('launch_reserved','launching','running','interrupt_requested','recovery_required')
           OR (s.status='exited' AND COALESCE(json_type(s.exit_json,'$.process_group_quiescent'),'')!='true'
              AND EXISTS(SELECT 1 FROM provider_validation_invocations i
                         WHERE i.id=s.provider_validation_invocation_id
                           AND i.state IN ('reserved','running','cancel_requested','delivery_unknown')))",
    )?;
    let checks = collect_json_rows(
        connection,
        "SELECT json_object('kind','check','id',c.id,'status',c.status,
            'recovery_root_pid',c.recovery_root_pid,'recovery_process_group_id',c.recovery_process_group_id,
            'recovery_anchor',c.recovery_anchor_json,'launch_boot_identity',c.launch_boot_identity,'cwd',c.cwd,
            'recorded_processes',json((SELECT json_group_array(json_array(pid,native_start_marker,process_group_id))
                FROM check_processes WHERE check_id=c.id)),
            'capture_evidence',CASE WHEN json_valid(c.evidence_json) THEN json_object(
                'capture_incomplete',c.evidence_json -> '$.capture_incomplete',
                'capture_settlement',c.evidence_json -> '$.capture_settlement') END,
            'recovery_capture_incomplete', EXISTS(SELECT 1 FROM recovery_records r WHERE r.state='attention_required'
                AND json_extract(r.detail_json,'$.check_id')=c.id
                AND json_extract(r.detail_json,'$.evidence.capture_incomplete')=1))
         FROM check_runs c WHERE c.status IN ('launch_reserved','running','recovery_required','launch_ambiguous')",
    )?;
    let mut claims = collect_json_rows(
        connection,
        "SELECT json_object('kind','claim','id',id,'attempt_id',attempt_id,'state',state,'repository_identity',repository_identity,'process_identity',process_identity_json) FROM claims WHERE state IN ('reserved','launching','running','unknown','stopping')",
    )?;
    let mut linked = cleanup::linked_places(connection)?
        .into_iter()
        .map(|source| {
            source
                .claim
                .context("Missing linked source claim before restore")
        })
        .collect::<Result<std::collections::BTreeSet<_>>>()?;
    for claim in &mut claims {
        if let Some(id) = claim["id"].as_str() {
            let proof = cleanup::parked(connection, id);
            if linked.remove(id) {
                claim["parked"] = proof
                    .context("Cannot verify the linked source before restore")?
                    .into();
                claim["linked"] = true.into();
            } else if let Ok(proof) = proof {
                claim["parked"] = proof.into();
            }
        }
    }
    if !linked.is_empty() {
        bail!("A linked source changed during restore preparation.")
    }
    let mut worktrees = collect_json_rows(
        connection,
        "SELECT json_object('kind','worktree','id',w.id,'attempt_id',w.attempt_id,'path',w.path,
         'state',w.state,'task',o.task_id,'owner_state',o.state,'generation',o.generation,'physical',d.generation)
         FROM workspaces w LEFT JOIN task_branch_owners o ON o.workspace_id=w.id
         LEFT JOIN delivery_workspaces d ON d.workspace_id=w.id",
    )?;
    for entry in &mut worktrees {
        cleanup::capture_reference(connection, entry)?;
    }
    let cmux = collect_json_rows(
        connection,
        "SELECT json_object('kind','cmux','id',id,'workspace_id',workspace_id,'surface_id',surface_id,'process_identity',process_identity_json) FROM cmux_session_surfaces WHERE surface_state IN ('opening','open','unknown')",
    )?;
    let cmux_workspaces = collect_json_rows(
        connection,
        "SELECT json_object('kind','cmux_workspace','id',id,'task_id',task_id,'workspace_id',workspace_id,'opening_surface_id',opening_surface_id,'state',state) FROM cmux_task_workspaces WHERE state IN ('opening','open','unknown')",
    )?;
    Ok(serde_json::json!({
        "sessions":sessions,
        "checks":checks,
        "claims":claims,
        "worktrees":worktrees,
        "cmux":cmux,
        "cmux_workspaces":cmux_workspaces,
    }))
}

fn collect_json_rows(connection: &Connection, sql: &str) -> Result<Vec<serde_json::Value>> {
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| {
        let value = row?;
        serde_json::from_str(&value).map_err(Into::into)
    })
    .collect()
}

fn require_restored_links(db: &Connection) -> Result<()> {
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_links l WHERE l.disposition!='retired'
         AND NOT EXISTS(SELECT 1 FROM target_parking_sources b
           JOIN parked_claims pc ON pc.task_id=b.task_id AND pc.attempt_id=b.attempt_id
           JOIN restored_parked_claims r ON r.claim_id=pc.id
           WHERE b.link_id=l.link_id AND b.task_id=l.source_task_id))",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        bail!("The linked source lost its parked claim. Keep the restore hold and review the task.")
    }
    Ok(())
}

fn validate_external_references(connection: &Connection) -> Result<()> {
    require_restored_links(connection)?;
    let mut parked = connection.prepare("SELECT claim_id,evidence FROM restored_parked_claims")?;
    for pair in parked.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, proof) = pair?;
        if cleanup::parked(connection, &id)? != proof {
            bail!("The retained workspace changed. Keep the restore hold and review the task.")
        }
    }
    let mut statement = connection
        .prepare("SELECT repository_path FROM projects UNION SELECT path FROM workspaces")?;
    let paths = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let missing: Vec<_> = paths
        .into_iter()
        .filter(|path| !cleanup::reference(connection, path).unwrap_or(false))
        .collect();
    if !missing.is_empty() {
        bail!(
            "restore hold cannot be released: registered repository paths remain unavailable: {}",
            missing.join(", ")
        )
    }
    Ok(())
}

fn verify_displaced_inventory(
    paths: &InstancePaths,
    evidence: &serde_json::Value,
    recorded_boot: Option<&str>,
) -> Result<()> {
    let current_boot = crate::supervisor::system_boot_identity()?;
    let inventory = crate::recovery::process_inventory()?;
    for category in ["sessions", "checks", "claims", "cmux"] {
        let entries = evidence
            .get(category)
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| anyhow!("displaced inventory is missing {category}"))?;
        for entry in entries {
            let kind = entry["kind"].as_str().unwrap_or(category);
            let id = entry["id"].as_str().unwrap_or("unknown");
            if category == "claims" && entry["parked"].is_string() {
                let store = Store::open_current_readonly(&paths.database)?;
                let connection = store.lock()?;
                let merged: Option<String> = connection.query_row(
                    "SELECT a.accepted_snapshot_id FROM claims c JOIN attempts a ON a.id=c.attempt_id AND a.task_id=c.task_id
                     WHERE c.id=?1 AND c.attempt_id=?2 AND c.state='complete' AND NOT ?3
                       AND a.accepted_snapshot_id IS NOT NULL",
                    rusqlite::params![id,entry["attempt_id"].as_str(),entry["linked"] == true], |r| r.get(0)).optional()?;
                if let Some(snapshot) = merged {
                    if crate::delivery::dependencies::recorded(&connection, &snapshot)? {
                        continue;
                    }
                }
                let proof = cleanup::parked(&connection, id)?;
                if entry["parked"] != proof {
                    bail!("The displaced parked claim changed. Check workspace ownership.")
                }
                continue;
            }
            let process = entry["process_identity"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(serde_json::from_str::<crate::domain::ProcessIdentity>)
                .transpose()
                .with_context(|| format!("parse displaced {kind} process identity {id}"))?;
            let anchor = entry["recovery_anchor"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(serde_json::from_str::<crate::domain::ProcessGenerationAnchor>)
                .transpose()
                .with_context(|| format!("parse displaced {kind} generation anchor {id}"))?;
            let recorded_processes = entry
                .get("recorded_processes")
                .filter(|_| matches!(category, "sessions" | "checks"))
                .map(Vec::<(u32, String, i32)>::deserialize)
                .transpose()
                .with_context(|| format!("parse displaced {kind} process identities {id}"))?;
            let check_processes_missing = category == "checks" && recorded_processes.is_none();
            let mut recorded = recorded_processes.unwrap_or_default();
            if category != "checks" || check_processes_missing {
                if let Some(process) = &process {
                    let root = (
                        process.pid,
                        process.native_start_marker.clone(),
                        process.process_group_id,
                    );
                    if !recorded.contains(&root) {
                        recorded.push(root);
                    }
                }
            }
            let group = entry["recovery_process_group_id"]
                .as_i64()
                .and_then(|value| i32::try_from(value).ok())
                .or_else(|| process.as_ref().map(|value| value.process_group_id));
            let launch_boot = entry["launch_boot_identity"].as_str();
            let verification = crate::recovery::verify_generation_absent_evidence(
                kind,
                id,
                &recorded,
                group,
                anchor.as_ref(),
                launch_boot,
                &current_boot,
                &inventory,
            )
            .and_then(|generation| {
                if category == "checks" && generation["source"] != "operating_system_boot_changed" {
                    if check_processes_missing {
                        bail!("the historical restore inventory has no recorded check process list; same-boot absence is unknown")
                    }
                    let capture_evidence = entry
                        .get("capture_evidence")
                        .filter(|value| value.is_object())
                        .context("displaced check capture evidence is missing or malformed")?;
                    let recovery_capture_incomplete =
                        match entry["recovery_capture_incomplete"].as_i64() {
                            Some(0) => false,
                            Some(1) => true,
                            _ => bail!("displaced check recovery capture marker is missing or malformed"),
                        };
                    crate::recovery::verify_capture_settlement(
                        id,
                        launch_boot,
                        capture_evidence,
                        recovery_capture_incomplete,
                        &generation,
                    )?;
                }
                Ok(())
            });
            if let Err(error) = verification {
                if !recorded_boot.is_some_and(|boot| {
                    crate::supervisor::boot_identity_proves_reboot(boot, &current_boot)
                }) {
                    return Err(error).with_context(|| {
                        format!("displaced {kind} {id} is not reconciled; a verified later OS boot can establish process quiescence")
                    });
                }
            }
        }
    }
    let worktrees = evidence
        .get("worktrees")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| anyhow!("displaced inventory is missing worktrees"))?;
    for entry in worktrees {
        cleanup::verify_displaced(paths, entry)
            .context("displaced worktree references remain unavailable")?;
    }
    Ok(())
}

fn sqlite_checks(connection: &Connection) -> Result<(String, u64)> {
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    let mut violations = 0_u64;
    while rows.next()?.is_some() {
        violations += 1;
    }
    Ok((integrity, violations))
}

fn open_sqlite_for_verification(path: &Path) -> Result<Connection> {
    let mut uri = Vec::with_capacity(path.as_os_str().as_bytes().len() + 32);
    uri.extend_from_slice(b"file:");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(*byte);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            uri.extend_from_slice(&[
                b'%',
                HEX[(*byte >> 4) as usize],
                HEX[(*byte & 0x0f) as usize],
            ]);
        }
    }
    uri.extend_from_slice(b"?immutable=1");
    // Verification must inspect only the bound main file, never create or consume sidecars.
    Connection::open_with_flags(
        PathBuf::from(OsString::from_vec(uri)),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("open SQLite database for verification {}", path.display()))
}

fn verify_sqlite_file(path: &Path) -> Result<()> {
    let connection = open_sqlite_for_verification(path)?;
    connection.pragma_update(None, "query_only", "ON")?;
    require_current_schema(&connection)?;
    let (integrity, foreign_keys) = sqlite_checks(&connection)?;
    if integrity != "ok" || foreign_keys != 0 {
        bail!(
            "SQLite verification failed for {}: integrity={integrity}, foreign_key_violations={foreign_keys}",
            path.display()
        )
    }
    Ok(())
}

fn load_manifest(backup: &Path) -> Result<(PathBuf, BackupManifest, PathBuf)> {
    let manifest_path = manifest_path(backup)?;
    let bytes = fs::read(&manifest_path)
        .with_context(|| format!("read backup manifest {}", manifest_path.display()))?;
    let manifest: BackupManifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse backup manifest {}", manifest_path.display()))?;
    if manifest.schema != MANIFEST_SCHEMA
        || manifest.sqlite_schema_version != CURRENT_SCHEMA_VERSION
        || manifest.database_file != "database.sqlite3"
        || manifest.integrity_check != "ok"
        || manifest.foreign_key_violations != 0
    {
        bail!("backup manifest is unsupported or was not recorded as verified")
    }
    let parent = manifest_path
        .parent()
        .context("backup manifest has no parent")?;
    let database = parent.join(&manifest.database_file);
    Ok((manifest_path, manifest, database))
}

fn manifest_path(backup: &Path) -> Result<PathBuf> {
    if backup.is_dir() {
        Ok(backup.join("manifest.json"))
    } else if backup
        .file_name()
        .is_some_and(|name| name == "manifest.json")
    {
        Ok(backup.to_owned())
    } else {
        bail!("backup must name a snapshot directory or manifest.json")
    }
}

pub(crate) fn default_backup_root(paths: &InstancePaths) -> Result<PathBuf> {
    let parent = paths.root.parent().context("instance root has no parent")?;
    let name = paths
        .root
        .file_name()
        .context("instance root has no directory name")?;
    Ok(parent.join(format!("{}.backups", name.to_string_lossy())))
}

pub(crate) fn backup_matches_source(bytes: &[u8], source: &str, size: u64) -> Result<bool> {
    let manifest: BackupManifest = serde_json::from_slice(bytes)?;
    Ok(manifest.schema == MANIFEST_SCHEMA
        && matches!(manifest.sqlite_schema_version, 1..=CURRENT_SCHEMA_VERSION)
        && manifest.source_instance.as_deref() == Some(source)
        && manifest.database_file == "database.sqlite3"
        && manifest.database_bytes == size
        && manifest.integrity_check == "ok"
        && manifest.foreign_key_violations == 0)
}

fn backup_root(paths: &InstancePaths, configured: Option<&Path>) -> Result<PathBuf> {
    if let Some(configured) = configured {
        if !configured.is_absolute() {
            bail!("--backup-dir must be an absolute path")
        }
        return resolve_missing(configured);
    }
    resolve_missing(&default_backup_root(paths)?)
}

fn validate_backup_instance_overlap(paths: &InstancePaths, destination: &Path) -> Result<()> {
    let root = resolve_missing(&paths.root)?;
    if destination.starts_with(&root) || root.starts_with(destination) {
        bail!("backup destination must not overlap the live instance tree")
    }
    Ok(())
}

fn validate_backup_destination(paths: &InstancePaths, destination: &Path) -> Result<()> {
    validate_backup_instance_overlap(paths, destination)?;
    if paths.database.exists() {
        let store = Store::open_current_readonly(&paths.database)?;
        let connection = store.lock()?;
        let mut statement = connection.prepare("SELECT repository_path FROM projects")?;
        let repositories = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for repository in repositories {
            let repository = resolve_missing(Path::new(&repository))?;
            if destination.starts_with(&repository) || repository.starts_with(destination) {
                bail!(
                    "backup destination overlaps registered repository {}",
                    repository.display()
                )
            }
        }
    }
    Ok(())
}

fn validate_restore_source(paths: &InstancePaths, database: &Path) -> Result<()> {
    let source = fs::canonicalize(database)?;
    let root = resolve_missing(&paths.root)?;
    if source.starts_with(&root) {
        bail!("restore source must not be inside the live instance tree")
    }
    if paths.database.exists() {
        let connection = match open_displaced_readonly(&paths.database) {
            Ok(connection) => connection,
            Err(error) if displaced_data_is_unreadable(&error) => return Ok(()),
            Err(error) => return Err(error).context("inspect restore source repository overlap"),
        };
        require_current_schema(&connection)?;
        let mut statement = connection.prepare("SELECT repository_path FROM projects")?;
        let repositories = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for repository in repositories {
            if source.starts_with(resolve_missing(Path::new(&repository))?) {
                bail!("restore source must not be inside a registered repository")
            }
        }
    }
    Ok(())
}

fn validate_private_backup(manifest: &Path, database: &Path) -> Result<()> {
    let manifest_parent = manifest.parent().context("manifest has no parent")?;
    validate_private_path(manifest_parent, true)?;
    validate_private_path(manifest, false)?;
    validate_private_path(database, false)
}

fn validate_private_path(path: &Path, directory: bool) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect private backup path {}", path.display()))?;
    if metadata.file_type().is_symlink() {
        bail!("backup paths must not be symlinks: {}", path.display())
    }
    if metadata.uid() != unsafe { libc::geteuid() } {
        bail!(
            "backup path is not owned by the current user: {}",
            path.display()
        )
    }
    let expected_type = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !expected_type || metadata.mode() & 0o077 != 0 {
        bail!(
            "backup path is not private or has the wrong type: {}",
            path.display()
        )
    }
    Ok(())
}

fn database_family(paths: &InstancePaths) -> [PathBuf; 3] {
    [
        paths.database.clone(),
        PathBuf::from(format!("{}-wal", paths.database.display())),
        PathBuf::from(format!("{}-shm", paths.database.display())),
    ]
}

fn capture_live_family_bindings(paths: &InstancePaths) -> Result<Vec<JournalFileBinding>> {
    validate_live_database_family(paths)?;
    database_family(paths)
        .into_iter()
        .filter(|path| path.exists())
        .map(|path| capture_file_binding(&path))
        .collect()
}

fn capture_file_binding(path: &Path) -> Result<JournalFileBinding> {
    let metadata = fs::metadata(path)?;
    Ok(JournalFileBinding {
        path: path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        bytes: metadata.len(),
        sha256: sha256_file(path)?,
    })
}

pub(crate) fn validate_live_database_family(paths: &InstancePaths) -> Result<()> {
    for path in database_family(paths) {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect live database file {}", path.display()))
            }
        };
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            bail!(
                "live database files must be regular, owner-owned, and not symlinks: {}",
                path.display()
            )
        }
    }
    Ok(())
}

fn validate_verified_retry(
    paths: &InstancePaths,
    backup: &Path,
    journal: &RestoreJournal,
) -> Result<()> {
    if journal.installed || journal.moves.iter().any(|item| item.disposition.is_some()) {
        bail!("verified restore retry is not at an untouched pre-displacement boundary")
    }
    let (manifest_path, manifest, backup_database) = load_manifest(backup)?;
    validate_private_backup(&manifest_path, &backup_database)?;
    let backup_database = fs::canonicalize(backup_database)?;
    if backup_database != journal.backup_database
        || sha256_file(&manifest_path)? != journal.backup_manifest_sha256
        || manifest.database_sha256 != journal.backup_database_sha256
        || sha256_file(&backup_database)? != journal.backup_database_sha256
    {
        bail!("verified restore retry must use the exact unchanged backup and manifest")
    }
    validate_private_path(&journal.staged_database, false)?;
    verify_sqlite_file(&journal.staged_database)?;
    if capture_file_binding(&journal.staged_database)? != journal.staged_binding
        || journal.staged_binding.sha256 != journal.backup_database_sha256
    {
        bail!("verified restore retry staged database no longer matches the journal")
    }
    let current_bindings = capture_live_family_bindings(paths)?;
    if current_bindings != journal.live_family_before {
        bail!("verified restore retry refused because the live database family changed")
    }
    Ok(())
}

fn validate_restore_journal(paths: &InstancePaths, journal: &RestoreJournal) -> Result<()> {
    let operation_id = uuid::Uuid::parse_str(&journal.operation_id)
        .context("restore journal operation ID is not a UUID")?;
    if operation_id.to_string() != journal.operation_id {
        bail!("restore journal operation ID is not canonical")
    }
    let expected_staged = paths
        .state
        .join(format!(".restore-{}.sqlite3", journal.operation_id));
    let expected_quarantine = paths
        .state
        .join("database-quarantine")
        .join(&journal.operation_id);
    if journal.staged_database != expected_staged || journal.quarantine != expected_quarantine {
        bail!("restore journal paths do not belong to the current instance and operation")
    }
    if journal.staged_binding.path != expected_staged
        || journal.staged_binding.sha256 != journal.backup_database_sha256
        || !valid_sha256(&journal.backup_manifest_sha256)
        || !valid_sha256(&journal.backup_database_sha256)
    {
        bail!("restore journal staged database binding is invalid")
    }
    private_directory(&journal.quarantine)?;
    match fs::symlink_metadata(&journal.staged_database) {
        Ok(metadata) => validate_owned_regular_file(
            &journal.staged_database,
            &metadata,
            "staged restore database",
        )?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect staged restore database"),
    }
    let expected_family = database_family(paths);
    if journal.moves.len() != expected_family.len() {
        bail!("restore journal must contain the exact live SQLite file family")
    }
    for (item, source) in journal.moves.iter().zip(expected_family.iter()) {
        let name = source
            .file_name()
            .context("live database family path has no file name")?;
        if item.source != *source || item.quarantine != expected_quarantine.join(name) {
            bail!("restore journal move paths do not match the current live SQLite family")
        }
        if !matches!(
            item.disposition.as_deref(),
            None | Some("moved") | Some("absent")
        ) {
            bail!("restore journal contains an unsupported move disposition")
        }
        match fs::symlink_metadata(&item.quarantine) {
            Ok(metadata) => validate_owned_regular_file(
                &item.quarantine,
                &metadata,
                "quarantined database file",
            )?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect quarantined database file"),
        }
    }
    let mut bound_paths = journal
        .live_family_before
        .iter()
        .map(|binding| binding.path.clone())
        .collect::<Vec<_>>();
    bound_paths.sort();
    bound_paths.dedup();
    if bound_paths.len() != journal.live_family_before.len()
        || bound_paths
            .iter()
            .any(|path| !expected_family.iter().any(|expected| expected == path))
        || journal
            .live_family_before
            .iter()
            .any(|binding| !valid_sha256(&binding.sha256))
    {
        bail!("restore journal live-family bindings are invalid")
    }
    Ok(())
}

fn validate_restore_file_bindings(paths: &InstancePaths, journal: &RestoreJournal) -> Result<()> {
    validate_live_database_family(paths)?;
    match &journal.phase {
        RestorePhase::Verified | RestorePhase::Displacing => {
            if journal.installed
                || (journal.phase == RestorePhase::Verified
                    && journal.moves.iter().any(|item| item.disposition.is_some()))
            {
                bail!("restore journal phase does not match its displacement state")
            }
            require_exact_file_binding(
                &journal.staged_database,
                &journal.staged_binding,
                "staged restore database",
            )?;
            for item in &journal.moves {
                validate_journal_move(journal, item, false)?;
            }
            Ok(())
        }
        RestorePhase::Installing => validate_installing_bindings(paths, journal),
        RestorePhase::HoldPending => {
            validate_installed_bindings(paths, journal, true, &["attention_required"])
        }
        RestorePhase::Completed => {
            validate_installed_bindings(paths, journal, false, &["attention_required"])
        }
        RestorePhase::Releasing => validate_installed_bindings(
            paths,
            journal,
            false,
            &["attention_required", "resolved_quiescent"],
        ),
        RestorePhase::Released => Ok(()),
    }
}

fn validate_installing_bindings(paths: &InstancePaths, journal: &RestoreJournal) -> Result<()> {
    if journal.moves.iter().any(|item| item.disposition.is_none()) {
        bail!("restore installation began before displacement was fully recorded")
    }
    let staged = observed_file_binding(&journal.staged_database, "staged restore database")?;
    let live = observed_file_binding(&paths.database, "installed restore database")?;
    let staged_waiting = staged
        .as_ref()
        .is_some_and(|actual| file_binding_matches(actual, &journal.staged_binding));
    let renamed_to_live = live
        .as_ref()
        .is_some_and(|actual| file_binding_matches(actual, &journal.staged_binding));
    if (staged_waiting && (live.is_some() || journal.installed))
        || (renamed_to_live && staged.is_some())
        || (!staged_waiting && !renamed_to_live)
    {
        bail!("restore installation no longer matches the recorded staged-file binding")
    }
    for item in &journal.moves {
        validate_journal_move(
            journal,
            item,
            renamed_to_live && item.source.as_path() == paths.database.as_path(),
        )?;
    }
    Ok(())
}

fn validate_installed_bindings(
    paths: &InstancePaths,
    journal: &RestoreJournal,
    allow_pre_hold: bool,
    accepted_hold_states: &[&str],
) -> Result<()> {
    if !journal.installed || journal.moves.iter().any(|item| item.disposition.is_none()) {
        bail!("restore hold phase does not have a fully installed database")
    }
    if observed_file_binding(&journal.staged_database, "staged restore database")?.is_some() {
        bail!("restore hold phase still has a staged database")
    }
    let live = observed_file_binding(&paths.database, "installed restore database")?
        .ok_or_else(|| anyhow!("restore hold phase is missing the installed database"))?;
    if !file_identity_matches(&live, &journal.staged_binding) {
        bail!("installed restore database no longer has the recorded staged-file identity")
    }
    let family = database_family(paths);
    let live_sidecars_before_hold_read = family
        .iter()
        .skip(1)
        .map(|path| observed_file_binding(path, "live SQLite sidecar"))
        .collect::<Result<Vec<_>>>()?;
    let exact_pre_hold = file_binding_matches(&live, &journal.staged_binding)
        && live_sidecars_before_hold_read
            .iter()
            .all(|sidecar| sidecar.is_none());
    let hold_state = if allow_pre_hold && exact_pre_hold {
        None
    } else {
        // Quarantine evidence must be exact before SQLite reads candidate
        // current-operation sidecars.
        for item in &journal.moves {
            validate_journal_move(journal, item, true)?;
        }
        validate_live_sidecars_against_displaced(journal, &live_sidecars_before_hold_read)?;
        let hold_state = matching_restore_hold_state(paths, journal);
        let live_sidecars_after_hold_read = family
            .iter()
            .skip(1)
            .map(|path| observed_file_binding(path, "live SQLite sidecar"))
            .collect::<Result<Vec<_>>>()?;
        validate_live_sidecars_against_displaced(journal, &live_sidecars_after_hold_read)?;
        hold_state?
    };
    let committed_current_hold = hold_state
        .as_deref()
        .is_some_and(|state| accepted_hold_states.contains(&state));
    if !committed_current_hold && !(allow_pre_hold && exact_pre_hold) {
        bail!("installed restore database lacks a committed hold for the current operation")
    }
    for item in &journal.moves {
        let live_source_allowed =
            item.source.as_path() == paths.database.as_path() || committed_current_hold;
        validate_journal_move(journal, item, live_source_allowed)?;
    }
    Ok(())
}

fn validate_live_sidecars_against_displaced(
    journal: &RestoreJournal,
    live_sidecars: &[Option<JournalFileBinding>],
) -> Result<()> {
    let checkpoint_bookkeeping_is_nondiscriminating = match (
        journal
            .moves
            .get(1)
            .and_then(|item| recorded_live_binding(journal, &item.source)),
        live_sidecars.first().and_then(Option::as_ref),
    ) {
        (Some(recorded), Some(actual)) => {
            recorded.bytes == 0 && actual.bytes == 0 && !file_identity_matches(actual, recorded)
        }
        _ => false,
    };
    for (item, actual) in journal.moves.iter().skip(1).zip(live_sidecars) {
        if let (Some(actual), Some(recorded)) =
            (actual, recorded_live_binding(journal, &item.source))
        {
            // A distinct empty WAL has no displaced frames; its paired SHM is
            // checkpoint bookkeeping.
            if file_identity_matches(actual, recorded)
                || (!checkpoint_bookkeeping_is_nondiscriminating
                    && file_contents_match(actual, recorded))
            {
                bail!(
                    "pre-restore SQLite sidecar reappeared at {}",
                    item.source.display()
                )
            }
        }
    }
    Ok(())
}

fn validate_journal_move(
    journal: &RestoreJournal,
    item: &JournalMove,
    live_source_allowed: bool,
) -> Result<()> {
    let recorded = recorded_live_binding(journal, &item.source);
    let source = observed_file_binding(&item.source, "live database file")?;
    let quarantine = observed_file_binding(&item.quarantine, "quarantined database file")?;
    if !live_source_allowed && item.disposition.is_some() && source.is_some() {
        bail!(
            "live database file reappeared after displacement: {}",
            item.source.display()
        )
    }
    let valid = match item.disposition.as_deref() {
        None => match recorded {
            Some(recorded) => {
                (source
                    .as_ref()
                    .is_some_and(|actual| file_binding_matches(actual, recorded))
                    && quarantine.is_none())
                    || (source.is_none()
                        && quarantine
                            .as_ref()
                            .is_some_and(|actual| file_binding_matches(actual, recorded)))
            }
            None => source.is_none() && quarantine.is_none(),
        },
        Some("moved") => {
            recorded.is_some_and(|recorded| {
                quarantine
                    .as_ref()
                    .is_some_and(|actual| file_binding_matches(actual, recorded))
            }) && (live_source_allowed || source.is_none())
        }
        Some("absent") => {
            recorded.is_none() && quarantine.is_none() && (live_source_allowed || source.is_none())
        }
        Some(_) => false,
    };
    if !valid {
        bail!(
            "restore move evidence no longer matches the recorded binding for {}",
            item.source.display()
        )
    }
    Ok(())
}

fn matching_restore_hold_state(
    paths: &InstancePaths,
    journal: &RestoreJournal,
) -> Result<Option<String>> {
    let store = Store::open_current_readonly(&paths.database)
        .context("open installed database to verify restore hold operation binding")?;
    let connection = store.lock()?;
    matching_restore_hold_state_in(&connection, journal)
}

fn matching_restore_hold_state_in(
    connection: &Connection,
    journal: &RestoreJournal,
) -> Result<Option<String>> {
    let quarantine_text = journal.quarantine.to_string_lossy();
    let quarantine: &str = quarantine_text.as_ref();
    connection
        .query_row(
            "SELECT state FROM recovery_records
             WHERE id=?1
               AND json_extract(detail_json,'$.operation_id')=?2
               AND json_extract(detail_json,'$.backup_database_sha256')=?3
               AND json_extract(detail_json,'$.quarantine')=?4",
            rusqlite::params![
                HOLD_ID,
                journal.operation_id.as_str(),
                journal.backup_database_sha256.as_str(),
                quarantine
            ],
            |row| row.get(0),
        )
        .optional()
        .context("read restore hold operation binding")
}

fn recorded_live_binding<'a>(
    journal: &'a RestoreJournal,
    path: &Path,
) -> Option<&'a JournalFileBinding> {
    journal
        .live_family_before
        .iter()
        .find(|binding| binding.path.as_path() == path)
}

fn observed_file_binding(path: &Path, description: &str) -> Result<Option<JournalFileBinding>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {description} {}", path.display()))
        }
    };
    validate_owned_regular_file(path, &metadata, description)?;
    Ok(Some(JournalFileBinding {
        path: path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        bytes: metadata.len(),
        sha256: sha256_file(path)
            .with_context(|| format!("hash {description} {}", path.display()))?,
    }))
}

fn require_exact_file_binding(
    path: &Path,
    recorded: &JournalFileBinding,
    description: &str,
) -> Result<()> {
    let actual = observed_file_binding(path, description)?
        .ok_or_else(|| anyhow!("{description} is missing: {}", path.display()))?;
    if !file_binding_matches(&actual, recorded) {
        bail!(
            "{description} no longer matches its recorded binding: {}",
            path.display()
        )
    }
    Ok(())
}

fn file_identity_matches(actual: &JournalFileBinding, recorded: &JournalFileBinding) -> bool {
    actual.device == recorded.device && actual.inode == recorded.inode
}

fn file_binding_matches(actual: &JournalFileBinding, recorded: &JournalFileBinding) -> bool {
    file_identity_matches(actual, recorded) && file_contents_match(actual, recorded)
}

fn file_contents_match(actual: &JournalFileBinding, recorded: &JournalFileBinding) -> bool {
    actual.bytes == recorded.bytes && actual.sha256 == recorded.sha256
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_owned_regular_file(
    path: &Path,
    metadata: &fs::Metadata,
    description: &str,
) -> Result<()> {
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!(
            "{description} must be regular, owner-owned, and not a symlink: {}",
            path.display()
        )
    }
    Ok(())
}

fn journal_path(paths: &InstancePaths) -> PathBuf {
    paths.state.join("database-restore-journal.json")
}

fn read_journal(paths: &InstancePaths) -> Result<Option<RestoreJournal>> {
    let path = journal_path(paths);
    match fs::symlink_metadata(&path) {
        Ok(_) => validate_private_path(&path, false)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("inspect {}", path.display())),
    }
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let journal: RestoreJournal = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse restore journal {}", path.display()))?;
    if journal.schema != JOURNAL_SCHEMA || journal.application_id != crate::store::APPLICATION_ID {
        bail!("unsupported database restore journal schema")
    }
    validate_restore_journal(paths, &journal)?;
    Ok(Some(journal))
}

fn persist_journal(paths: &InstancePaths, journal: &RestoreJournal) -> Result<()> {
    write_private_json(&journal_path(paths), journal)
}

fn write_private_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("private JSON path has no parent")?;
    create_private_directory(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    sync_directory(parent)
}

fn copy_private(source: &Path, destination: &Path) -> Result<()> {
    let mut input = File::open(source)?;
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)?;
    std::io::copy(&mut input, &mut output)?;
    output.sync_all()?;
    sync_directory(
        destination
            .parent()
            .context("restore staging has no parent")?,
    )
}

fn create_private_directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        bail!(
            "directory must be owned and not a symlink: {}",
            path.display()
        )
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    private_directory(path)
}

fn private_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        bail!(
            "directory must be private, owned, and not a symlink: {}",
            path.display()
        )
    }
    Ok(())
}

fn set_private_file(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || metadata.uid() != unsafe { libc::geteuid() } {
        bail!("file must be owned and not a symlink: {}", path.display())
    }
    Ok(())
}

fn sync_file(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(hex::encode(digest.finalize()))
}

fn resolve_missing(path: &Path) -> Result<PathBuf> {
    let mut current = path;
    let mut missing = Vec::new();
    while !current.exists() {
        missing.push(
            current
                .file_name()
                .context("path has no existing ancestor")?
                .to_owned(),
        );
        current = current.parent().context("path has no existing ancestor")?;
    }
    let mut resolved = fs::canonicalize(current)?;
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn source_backup_budget(paths: &InstancePaths, source: &Connection) -> Result<u64> {
    let pages: i64 = source.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    let page_size: i64 = source.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    validate_live_database_family(paths)?;
    let main_bytes = fs::metadata(&paths.database)
        .context("read main database size for capacity preflight")?
        .len();
    backup_budget(pages, page_size, main_bytes)
}

fn backup_budget(pages: i64, page_size: i64, main_bytes: u64) -> Result<u64> {
    if pages <= 0 || page_size <= 0 {
        bail!("database capacity sizing requires positive page count and page size")
    }
    let logical_bytes = (pages as u64)
        .checked_mul(page_size as u64)
        .context("logical database size overflow")?;
    logical_bytes
        .max(main_bytes)
        .checked_mul(2)
        .context("backup capacity budget overflow")
}

fn existing_capacity_ancestor(path: &Path) -> Result<PathBuf> {
    let resolved = resolve_missing(path)?;
    resolved
        .ancestors()
        .find(|item| item.exists())
        .map(Path::to_owned)
        .context("capacity path has no existing ancestor")
}

pub(crate) fn available_capacity(path: &Path) -> Result<u64> {
    #[cfg(test)]
    if TEST_NO_CAPACITY.with(|armed| armed.replace(false)) {
        return Ok(0);
    }
    let existing = existing_capacity_ancestor(path)?;
    let c_path = std::ffi::CString::new(existing.as_os_str().as_encoded_bytes())?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the output only on success; the C path lives through the call.
    if unsafe { libc::statvfs(c_path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("inspect available database capacity");
    }
    let stats = unsafe { stats.assume_init() };
    (stats.f_bavail as u64)
        .checked_mul(stats.f_frsize as u64)
        .context("available database capacity overflow")
}

fn require_capacity(path: &Path, required: u64) -> Result<()> {
    let available = available_capacity(path)
        .with_context(|| format!("inspect capacity at {}", path.display()))?;
    if available < required {
        bail!(
            "insufficient capacity at {}: {available} bytes available, {required} required",
            path.display()
        )
    }
    Ok(())
}

fn prune_backups(
    root: &Path,
    newest: &Path,
    source_instance: &str,
    control: Option<&OnlineBackupControl>,
) -> Result<()> {
    let check_control = || -> Result<()> {
        if let Some(control) = control {
            control.check()?;
        }
        Ok(())
    };
    #[cfg(test)]
    if let Some(hook) = control.and_then(|control| control.copy_hook.as_ref()) {
        hook();
    }
    check_control()?;
    let now = Utc::now();
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(root)? {
        check_control()?;
        let path = entry?.path();
        if !path.is_dir()
            || path
                .file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"."))
        {
            continue;
        }
        check_control()?;
        let Ok((_, manifest, _)) = load_manifest(&path) else {
            continue;
        };
        // Ownerless and other-instance points never count against or yield to this domain's limits.
        if manifest.source_instance.as_deref() != Some(source_instance) {
            continue;
        }
        check_control()?;
        if !app_owned_snapshot(&path)? {
            continue;
        }
        check_control()?;
        let verified = verify(&path);
        #[cfg(test)]
        if let Some(hook) = control.and_then(|control| control.copy_hook.as_ref()) {
            hook();
        }
        check_control()?;
        if verified.is_err() {
            continue;
        }
        let Ok(created) = DateTime::parse_from_rfc3339(&manifest.created_at) else {
            continue;
        };
        snapshots.push((path, created.with_timezone(&Utc), manifest.database_bytes));
    }
    snapshots.sort_by(|left, right| (&left.1, &left.0).cmp(&(&right.1, &right.0)));
    let mut total = snapshots.iter().try_fold(0_u64, |sum, (_, _, size)| {
        sum.checked_add(*size)
            .context("retention snapshot size overflow")
    })?;
    let mut count = snapshots.len();
    let mut deletion_started = false;
    let deletion = (|| -> Result<()> {
        for (path, created, size) in snapshots {
            check_control()?;
            if path == newest {
                continue;
            }
            let expired = now.signed_duration_since(created).num_days() > MAX_BACKUP_AGE_DAYS;
            if count > MAX_BACKUPS || total > MAX_BACKUP_BYTES || expired {
                deletion_started = true;
                fs::remove_dir_all(&path).with_context(|| {
                    format!("prune verified application backup {}", path.display())
                })?;
                count -= 1;
                total = total.saturating_sub(size);
                #[cfg(test)]
                if let Some(hook) = control.and_then(|control| control.copy_hook.as_ref()) {
                    hook();
                }
                check_control()?;
            }
        }
        check_control()
    })();
    if deletion.is_err() && !deletion_started {
        return deletion;
    }
    // A stopped or partially failed deletion still needs its directory bookkeeping synced.
    let directory_sync = sync_directory(root);
    #[cfg(test)]
    if let Some(hook) = control.and_then(|control| control.copy_hook.as_ref()) {
        hook();
    }
    match (deletion, directory_sync) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(error)) | (Err(error), Ok(())) => Err(error),
        (Err(error), Err(sync_error)) => Err(error.context(format!(
            "retention directory sync also failed: {sync_error:#}"
        ))),
    }
}

fn app_owned_snapshot(path: &Path) -> Result<bool> {
    let mut names = fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names
        == vec![
            std::ffi::OsString::from("database.sqlite3"),
            std::ffi::OsString::from("manifest.json"),
        ])
}

#[cfg(test)]
mod parked_tests;

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::InstancePaths;

    #[test]
    fn scheduled_backup_options_refuse_invalid_startup_without_filesystem_effects() {
        let root = std::env::temp_dir().join(format!("agentpane-options-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        assert!(BackupOptions::default().resolve(&paths).unwrap().is_none());
        for options in [
            BackupOptions {
                every_hours: None,
                directory: Some(paths.root.with_extension("backups")),
            },
            BackupOptions {
                every_hours: Some(0),
                directory: None,
            },
            BackupOptions {
                every_hours: Some(721),
                directory: None,
            },
            BackupOptions {
                every_hours: Some(1),
                directory: Some(PathBuf::from("relative")),
            },
            BackupOptions {
                every_hours: Some(1),
                directory: Some(paths.root.join("backups")),
            },
        ] {
            assert!(options.resolve(&paths).is_err());
        }
        for hours in [1, 24, 720] {
            let (interval, destination) = BackupOptions {
                every_hours: Some(hours),
                directory: None,
            }
            .resolve(&paths)
            .unwrap()
            .unwrap();
            assert_eq!(interval, Duration::from_secs(u64::from(hours) * 3600));
            assert_eq!(destination, paths.root.with_extension("backups"));
            assert!(!destination.exists());
        }
        assert!(!paths.root.exists());
    }

    #[test]
    fn online_backup_pins_committed_wal_without_serializing_live_writer_and_keeps_same_lock() {
        let root = std::env::temp_dir().join(format!("agentpane-online-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        let destination = paths.root.with_extension("backups");
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        store.lock().unwrap().execute_batch(
            "PRAGMA wal_autocheckpoint=0;
             INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('before','before','service','fixture','fixture','fixture','{}','2026-01-01T00:00:00Z');"
        ).unwrap();
        let pinned = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let mut control = OnlineBackupControl::new(Arc::new(AtomicBool::new(false)));
        let hook_pinned = pinned.clone();
        let hook_release = release.clone();
        let first = AtomicBool::new(true);
        control.copy_hook = Some(Arc::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                hook_pinned.wait();
                hook_release.wait();
            }
        }));
        let lock = Arc::new(InstanceLock::acquire(&paths).unwrap());
        let worker_lock = Arc::clone(&lock);
        let worker_paths = paths.clone();
        let worker_destination = destination.clone();
        let worker = std::thread::spawn(move || {
            backup_online(&worker_paths, worker_lock, &worker_destination, &control)
        });
        pinned.wait();
        drop(lock);
        store.lock().unwrap().execute_batch(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('after','after','service','fixture','fixture','fixture','{}','2026-01-01T00:00:00Z');"
        ).unwrap();
        assert!(backup(&paths, Some(&destination))
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        assert!(restore(&paths, &destination)
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        assert!(!destination.exists());
        release.wait();
        let result = worker.join().unwrap().unwrap();
        assert!(matches!(result.publication, BackupPublication::Complete));
        let snapshot = PathBuf::from(result.snapshot["backup"].as_str().unwrap());
        verify(&snapshot).unwrap();
        let connection = open_sqlite_for_verification(&snapshot.join("database.sqlite3")).unwrap();
        let ids: Vec<String> = connection
            .prepare("SELECT id FROM audit_events ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, ["before"]);
        assert_eq!(
            store
                .lock()
                .unwrap()
                .query_row("SELECT count(*) FROM audit_events", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        drop(InstanceLock::acquire(&paths).unwrap());
        drop(connection);
        drop(store);
        fs::remove_dir_all(paths.root).unwrap();
        fs::remove_dir_all(destination).unwrap();
    }

    #[test]
    fn online_backup_failures_preserve_staging_and_report_observed_publication() {
        let root =
            std::env::temp_dir().join(format!("agentpane-online-failure-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        let destination = paths.root.with_extension("backups");
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let first = backup(&paths, Some(&destination)).unwrap();
        let first_path = PathBuf::from(first["backup"].as_str().unwrap());
        let lock = Arc::new(InstanceLock::acquire(&paths).unwrap());
        let control = OnlineBackupControl::new(Arc::new(AtomicBool::new(false)));
        TEST_NO_CAPACITY.with(|armed| armed.set(true));
        let error = backup_online(&paths, lock.clone(), &destination, &control)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("backup destination capacity"));
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 1);
        TEST_INTERRUPT_BACKUP_BEFORE_PUBLISH.with(|armed| armed.set(true));
        let error = backup_online(&paths, lock.clone(), &destination, &control)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("injected interruption"));
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
        for failure in ["sync", "retention"] {
            TEST_BACKUP_PUBLICATION_FAILURE.with(|armed| armed.set(Some(failure)));
            let result = backup_online(&paths, lock.clone(), &destination, &control).unwrap();
            match (&result.publication, failure) {
                (BackupPublication::DurabilityUnconfirmed(cause), "sync") => {
                    assert!(cause.contains("directory sync"))
                }
                (BackupPublication::RetentionWarning(cause), "retention") => {
                    assert!(cause.contains("retention"))
                }
                _ => panic!("publication failure was flattened or misreported"),
            }
            let path = PathBuf::from(result.snapshot["backup"].as_str().unwrap());
            verify(&path).unwrap();
            assert!(result
                .require_complete()
                .unwrap_err()
                .to_string()
                .contains(path.to_str().unwrap()));
        }
        assert_eq!(
            verify(&first_path).unwrap()["database_sha256"],
            first["database_sha256"]
        );
        drop(lock);
        for failure in ["sync", "retention"] {
            TEST_BACKUP_PUBLICATION_FAILURE.with(|armed| armed.set(Some(failure)));
            assert!(
                backup(&paths, Some(&destination)).is_err(),
                "offline publication must fail closed"
            );
        }
        drop(store);
        fs::remove_dir_all(paths.root).unwrap();
        fs::remove_dir_all(destination).unwrap();
    }

    #[test]
    fn online_backup_cancel_between_batches_and_expired_deadline_never_publish() {
        let root =
            std::env::temp_dir().join(format!("agentpane-online-cancel-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        let destination = paths.root.with_extension("backups");
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        store.lock().unwrap().execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('sizing','sizing','service','fixture','fixture','fixture',json_object('payload',?1),'2026-01-01T00:00:00Z')",
            ["x".repeat(1024 * 1024)],
        ).unwrap();
        let lock = Arc::new(InstanceLock::acquire(&paths).unwrap());
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut control = OnlineBackupControl::new(cancelled.clone());
        let calls = std::sync::atomic::AtomicUsize::new(0);
        control.copy_hook = Some(Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) == 1 {
                cancelled.store(true, Ordering::SeqCst);
            }
        }));
        let error = backup_online(&paths, lock.clone(), &destination, &control)
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("cancelled"));
        let source = Store::open_current_readonly(&paths.database).unwrap();
        let connection = source.lock().unwrap();
        let transaction = connection.unchecked_transaction().unwrap();
        require_current_schema(&transaction).unwrap();
        let mut expired = OnlineBackupControl::new(Arc::new(AtomicBool::new(false)));
        expired.deadline = Instant::now();
        let error = copy_backup_locked(&destination, &transaction, Some(&expired))
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("deadline"));
        let copied = copy_backup_locked(&destination, &transaction, None).unwrap();
        drop(transaction);
        drop(connection);
        drop(source);
        let error = finalize_backup(&destination, copied, "test-instance", Some(&expired))
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("deadline"));
        let entries: Vec<_> = fs::read_dir(&destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .all(|name| name.to_string_lossy().ends_with(".staging")));
        drop(lock);
        drop(store);
        fs::remove_dir_all(paths.root).unwrap();
        fs::remove_dir_all(destination).unwrap();
    }

    #[test]
    fn online_backup_postpublication_stop_preserves_snapshot_and_bounds_retention_work() {
        for deadline in [false, true] {
            for boundary in ["publication", "verification", "deletion"] {
                let root = std::env::temp_dir()
                    .join(format!("agentpane-retention-stop-{}", uuid::Uuid::new_v4()));
                let paths = InstancePaths::resolve(Some(root)).unwrap();
                let destination = paths.root.with_extension("backups");
                paths.create().unwrap();
                let store = Store::open(&paths.database).unwrap();
                let older: Vec<_> = (0..3)
                    .map(|_| {
                        let snapshot = backup(&paths, Some(&destination)).unwrap();
                        PathBuf::from(snapshot["backup"].as_str().unwrap())
                    })
                    .collect();
                for path in &older {
                    let (manifest_path, mut manifest, _) = load_manifest(path).unwrap();
                    manifest.created_at = "2000-01-01T00:00:00Z".to_owned();
                    write_private_json(&manifest_path, &manifest).unwrap();
                }
                let stop_at = match boundary {
                    "publication" => 1,
                    "verification" => 2,
                    "deletion" => older.len() + 3,
                    _ => unreachable!(),
                };
                let cancelled = Arc::new(AtomicBool::new(false));
                let mut control = OnlineBackupControl::new(cancelled.clone());
                let observed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let hook_observed = observed.clone();
                let hook_older = older.clone();
                let hook_destination = destination.clone();
                control.copy_hook = Some(Arc::new(move || {
                    let published = fs::read_dir(&hook_destination).unwrap().any(|entry| {
                        let path = entry.unwrap().path();
                        !hook_older.contains(&path)
                            && !path.file_name().unwrap().as_bytes().starts_with(b".")
                    });
                    if !published {
                        return;
                    }
                    if hook_observed.fetch_add(1, Ordering::SeqCst) + 1 == stop_at {
                        if deadline {
                            TEST_BACKUP_PUBLICATION_FAILURE
                                .with(|failure| failure.set(Some("deadline")));
                        } else {
                            cancelled.store(true, Ordering::SeqCst);
                        }
                    }
                }));
                let lock = Arc::new(InstanceLock::acquire(&paths).unwrap());
                let result = backup_online(&paths, lock.clone(), &destination, &control).unwrap();
                let BackupPublication::RetentionWarning(cause) = &result.publication else {
                    panic!("postpublication stop must report durable incomplete retention")
                };
                assert!(cause.contains(if deadline { "deadline" } else { "cancelled" }));
                let newest = PathBuf::from(result.snapshot["backup"].as_str().unwrap());
                assert_eq!(
                    verify(&newest).unwrap()["operation_id"],
                    result.snapshot["operation_id"]
                );
                let removed = if boundary == "deletion" { 1 } else { 0 };
                assert_eq!(older.iter().filter(|path| !path.exists()).count(), removed);
                assert_eq!(
                    observed.load(Ordering::SeqCst),
                    stop_at + removed,
                    "after a deletion, only its required directory sync may follow the stop"
                );
                assert!(TEST_BACKUP_PUBLICATION_FAILURE.with(|failure| failure.get().is_none()));
                for path in older.iter().filter(|path| path.exists()) {
                    verify(path).unwrap();
                }
                drop(lock);
                drop(store);
                fs::remove_dir_all(paths.root).unwrap();
                fs::remove_dir_all(destination).unwrap();
            }
        }
    }

    #[test]
    fn online_backup_postpublication_cancel_keeps_same_lock_until_worker_completes() {
        let root = std::env::temp_dir().join(format!(
            "agentpane-published-worker-{}",
            uuid::Uuid::new_v4()
        ));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        let destination = paths.root.with_extension("backups");
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut control = OnlineBackupControl::new(cancelled.clone());
        let release = Arc::new(std::sync::Barrier::new(2));
        let hook_release = release.clone();
        let hook_destination = destination.clone();
        let (published_tx, published_rx) = std::sync::mpsc::channel();
        let first = AtomicBool::new(true);
        control.copy_hook = Some(Arc::new(move || {
            let published = fs::read_dir(&hook_destination).ok().and_then(|entries| {
                entries
                    .map(|entry| entry.unwrap().path())
                    .find(|path| !path.file_name().unwrap().as_bytes().starts_with(b"."))
            });
            if let Some(published) = published {
                if first.swap(false, Ordering::SeqCst) {
                    published_tx.send(published).unwrap();
                    hook_release.wait();
                }
            }
        }));
        let lock = Arc::new(InstanceLock::acquire(&paths).unwrap());
        let worker_lock = lock.clone();
        let worker_paths = paths.clone();
        let worker_destination = destination.clone();
        let worker = std::thread::spawn(move || {
            backup_online(&worker_paths, worker_lock, &worker_destination, &control)
        });
        let newest = published_rx.recv().unwrap();
        let verified = verify(&newest).unwrap();
        cancelled.store(true, Ordering::SeqCst);
        drop(lock);
        assert!(backup(&paths, Some(&destination))
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        assert!(restore(&paths, &newest)
            .unwrap_err()
            .to_string()
            .contains("another AgentPane instance"));
        release.wait();
        let result = worker.join().unwrap().unwrap();
        assert!(matches!(
            result.publication,
            BackupPublication::RetentionWarning(_)
        ));
        assert_eq!(result.snapshot["operation_id"], verified["operation_id"]);
        assert_eq!(
            verify(&newest).unwrap()["database_sha256"],
            verified["database_sha256"]
        );
        drop(InstanceLock::acquire(&paths).unwrap());
        drop(store);
        fs::remove_dir_all(paths.root).unwrap();
        fs::remove_dir_all(destination).unwrap();
    }

    #[test]
    fn capacity_refusal_is_explicit() {
        let path =
            std::env::temp_dir().join(format!("agentpane-capacity-{}", uuid::Uuid::new_v4()));
        create_private_directory(&path).unwrap();
        let error = require_capacity(&path, u64::MAX).unwrap_err().to_string();
        assert!(error.contains("insufficient capacity"));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn backup_capacity_counts_committed_wal_growth_and_rejects_overflow() {
        let root = std::env::temp_dir().join(format!("agentpane-sizing-{}", uuid::Uuid::new_v4()));
        let paths = InstancePaths::resolve(Some(root)).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let connection = store.lock().unwrap();
        connection
            .execute_batch("PRAGMA main.wal_checkpoint(TRUNCATE); PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        connection.execute(
            "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
             VALUES('sizing','sizing','service','fixture','fixture','fixture',json_object('payload',?1),'2026-01-01T00:00:00Z')",
            ["x".repeat(1024 * 1024)],
        ).unwrap();
        let pages: u64 = connection
            .query_row("PRAGMA page_count", [], |row| row.get(0))
            .unwrap();
        let page_size: u64 = connection
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        let logical = pages * page_size;
        let main = fs::metadata(&paths.database).unwrap().len();
        let wal = fs::metadata(&database_family(&paths)[1]).unwrap().len();
        assert!(logical > main);
        assert!(wal > 0);
        assert_eq!(
            source_backup_budget(&paths, &connection).unwrap(),
            2 * logical
        );
        assert_eq!(backup_budget(1, 4096, 8192).unwrap(), 16384);
        for (pages, size, main) in [
            (0, 4096, 1),
            (1, -1, 1),
            (i64::MAX, i64::MAX, 0),
            (1, 1, u64::MAX),
        ] {
            assert!(backup_budget(pages, size, main).is_err());
        }
        drop(connection);
        drop(store);
        fs::remove_dir_all(paths.root).unwrap();
    }

    #[test]
    fn interrupted_staged_backup_does_not_publish_or_replace_verified_backup() {
        let root = std::env::temp_dir().join(format!("agentpane-backup-{}", uuid::Uuid::new_v4()));
        let destination = root.with_extension("backups");
        let paths = InstancePaths::resolve(Some(root.clone())).unwrap();
        paths.create().unwrap();
        let store = Store::open(&paths.database).unwrap();
        let first = backup(&paths, Some(&destination)).unwrap();
        let first_path = PathBuf::from(first["backup"].as_str().unwrap());
        let first_hash = first["database_sha256"].clone();

        TEST_INTERRUPT_BACKUP_BEFORE_PUBLISH.with(|armed| armed.set(true));
        let error = backup(&paths, Some(&destination)).unwrap_err();
        assert!(format!("{error:#}").contains("injected interruption"));
        assert!(destination.join(first_path.file_name().unwrap()).exists());
        assert_eq!(verify(&first_path).unwrap()["database_sha256"], first_hash);
        let entries: Vec<_> = fs::read_dir(&destination)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            entries.len(),
            2,
            "one published backup and one staging directory"
        );
        assert!(entries
            .iter()
            .any(|name| name.to_string_lossy().ends_with(".staging")));
        assert!(entries
            .iter()
            .any(|name| name == first_path.file_name().unwrap()));

        drop(store);
        let reopened = Store::open_current_readonly(&paths.database).unwrap();
        require_current_schema(&reopened.lock().unwrap()).unwrap();
        drop(reopened);
        let next = backup(&paths, Some(&destination)).unwrap();
        assert_ne!(next["backup"], first["backup"]);
        assert!(verify(&first_path).is_ok());
        assert!(verify(Path::new(next["backup"].as_str().unwrap())).is_ok());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&destination).unwrap();
    }
}
