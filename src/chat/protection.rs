use super::{
    protocol::{Command, ProjectReview},
    Refused,
};
use crate::{
    domain::{ExecutableFingerprint, Provider},
    operations::Application,
    providers,
    store::Store,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

const UNAVAILABLE: &str =
    "To open Chat, install a verified Claude Code build for version 2.1.357 or 2.1.358.";
pub(super) const MODEL: &str = "claude-opus-5-6";
pub(super) const EFFORT: &str = "high";
pub(super) const WARNING: &str = "Text only. Claude Code uses its normal Mac sign-in and can reach task files outside this folder. Sending may incur charges. Replies may contain sensitive information. Codex, AGY and Ask separately are unavailable.";

pub(super) fn verified_version(digest: &str) -> Option<&'static str> {
    match digest {
        "4c40d6fb7cbac09dd86f1eeacf57c87f658b4a59d55a9c0c99fd9a43c5303a30" => {
            Some("2.1.357 (Claude Code)")
        }
        "3d2258f595959d3fc8034b80c91dde095774637dbaddc791b21f5013c35e1763" => {
            Some("2.1.358 (Claude Code)")
        }
        _ => None,
    }
}

pub(super) fn eligible(store: &Store) -> Result<ExecutableFingerprint> {
    ensure!(
        cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && Path::new("/usr/bin/sandbox-exec").is_file(),
        "Chat needs the verified Apple silicon macOS sandbox."
    );
    let catalog = store
        .compatibility_bundles
        .catalog()
        .context("Chat needs the current signed withdrawal list.")?;
    let path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("claude"))
        .find(|path| path.is_file())
        .context(UNAVAILABLE)?;
    let image = providers::executable_fingerprint(&path)
        .context("Cannot verify the local Claude executable.")?;
    let digest = image.sha256.as_deref().context(UNAVAILABLE)?;
    let version = verified_version(digest).context(UNAVAILABLE)?;
    ensure!(
        fs::metadata(&image.canonical_path)?.mode() & 0o111 != 0,
        "Claude Code cannot run. Check its executable permissions."
    );
    catalog
        .require_first_use_mapping(
            Provider::Claude,
            version,
            version,
            "chat",
            digest,
            &image.helper_sha256,
        )
        .context("The current signed policy does not allow this Claude build for Chat.")?;
    Ok(image)
}

pub(super) fn overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

pub(super) fn folder_key(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        path.is_absolute() && meta.is_dir() && path.canonicalize()?.as_os_str() == path.as_os_str(),
        "Select the physical folder directly, without links or aliases."
    );
    Ok(format!("{}:{}", meta.dev(), meta.ino()))
}

#[derive(Clone, PartialEq)]
pub(crate) struct Folder {
    pub(crate) id: String,
    pub(crate) version: i64,
    pub(crate) path: String,
    epoch: String,
    key: String,
    closing: bool,
}

fn open_folders(store: &Store) -> Result<Vec<Folder>> {
    open_folders_in(&*store.lock()?)
}

pub(super) fn open_folders_in(db: &rusqlite::Connection) -> Result<Vec<Folder>> {
    let mut statement = db.prepare(
        "SELECT id,version,folder,folder_key,state IN ('closing','held'),epoch
         FROM chats WHERE state!='closed' ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(Folder {
            id: row.get(0)?,
            version: row.get(1)?,
            path: row.get(2)?,
            key: row.get(3)?,
            closing: row.get(4)?,
            epoch: row.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Folder {
    fn needs_probe(&self, active: &HashMap<String, String>) -> bool {
        !self.closing
            && !active.contains_key(&self.path)
            && !active.values().any(|key| key == &self.key)
    }
}

struct FolderScan {
    input: Vec<Folder>,
    deadline: std::time::Instant,
    answer: std::sync::Mutex<Option<Vec<Folder>>>,
    ready: std::sync::Condvar,
}

struct FolderWorker {
    job: std::thread::JoinHandle<()>,
    scan: std::sync::Arc<FolderScan>,
}

#[derive(Default)]
pub(crate) struct FolderChecks {
    workers: std::sync::Mutex<Vec<FolderWorker>>,
    joining: std::sync::Mutex<()>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // A filesystem call can outlive its deadline. Keep its path and
    // recorded device/inode reserved across chat versions until it returns.
    probing: std::sync::Arc<std::sync::Mutex<HashMap<String, String>>>,
    pause: std::sync::Mutex<Option<ProbePause>>,
    #[cfg(test)]
    verified_pause: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

struct ProbePause {
    chat: String,
    started: std::sync::mpsc::Sender<()>,
    resume: std::sync::mpsc::Receiver<()>,
}

impl FolderChecks {
    pub(super) fn pause_next(
        &self,
        chat: &str,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (started, ready) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        *self.pause.lock().unwrap() = Some(ProbePause {
            chat: chat.to_owned(),
            started,
            resume,
        });
        (ready, release)
    }

    #[cfg(test)]
    pub(super) fn pause_next_verified_after_scan(&self) -> std::sync::mpsc::Sender<()> {
        let (release, resume) = std::sync::mpsc::channel();
        *self.verified_pause.lock().unwrap() = Some(resume);
        release
    }

    pub(crate) fn stop(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn quiet(&self) -> bool {
        let Ok(_joining) = self.joining.try_lock() else {
            return false;
        };
        let Ok(mut workers) = self.workers.try_lock() else {
            return false;
        };
        if workers.iter().any(|worker| !worker.job.is_finished()) {
            return false;
        }
        for worker in workers.drain(..) {
            let _ = worker.job.join();
        }
        true
    }

    pub(crate) fn finish(&self) {
        self.stop();
        // Signal pending joins to quiet() while letting outstanding scans
        // observe cancellation without waiting on the filesystem.
        let _joining = self.joining.lock().unwrap_or_else(|e| e.into_inner());
        let workers = std::mem::take(&mut *self.workers.lock().unwrap_or_else(|e| e.into_inner()));
        for worker in workers {
            let _ = worker.job.join();
        }
    }

    pub(crate) fn holds(&self, store: &Store) -> Result<Vec<Folder>> {
        self.scan(store).map(|(held, _)| held)
    }

    pub(crate) fn verified(&self, store: &Store) -> Result<Vec<Folder>> {
        let (_, verified) = self.scan(store)?;
        #[cfg(test)]
        {
            let pause = self.verified_pause.lock().unwrap().take();
            if let Some(resume) = pause {
                resume
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .context("Waiting for the test to release the folder scan caller")?;
            }
        }
        Ok(verified)
    }

    fn scan(&self, store: &Store) -> Result<(Vec<Folder>, Vec<Folder>)> {
        use std::sync::atomic::Ordering;
        let folders = open_folders(store)?;
        if folders.is_empty() || self.cancelled.load(Ordering::Acquire) {
            return Ok((folders, Vec::new()));
        }
        // Keep ownership of a blocked syscall. One replacement scan can
        // verify the remaining folders after Close, without spawning a new
        // thread on each poll of the same unavailable volume.
        let mut workers = self.workers.lock().unwrap_or_else(|e| e.into_inner());
        if self.cancelled.load(Ordering::Acquire) {
            return Ok((folders, Vec::new()));
        }
        while let Some(index) = workers.iter().position(|w| w.job.is_finished()) {
            let _ = workers.swap_remove(index).job.join();
        }
        let scan = if let Some(worker) = workers
            .iter()
            .find(|w| w.scan.input == folders && std::time::Instant::now() < w.scan.deadline)
        {
            worker.scan.clone()
        } else {
            if workers.len() >= 2 {
                return Ok((folders, Vec::new()));
            }
            {
                let active = self.probing.lock().unwrap_or_else(|e| e.into_inner());
                if !folders.iter().any(|folder| folder.needs_probe(&active)) {
                    return Ok((folders, Vec::new()));
                }
            }
            let scan = std::sync::Arc::new(FolderScan {
                input: folders.clone(),
                deadline: std::time::Instant::now() + std::time::Duration::from_millis(500),
                answer: Default::default(),
                ready: Default::default(),
            });
            let work = scan.clone();
            let cancelled = self.cancelled.clone();
            let probing = self.probing.clone();
            let mut pause = if cfg!(test) || store.compatibility_bundles.is_synthetic() {
                self.pause.lock().unwrap().take()
            } else {
                None
            };
            let job = std::thread::Builder::new()
                .name("chat-folders".into())
                .spawn(move || {
                    let mut missing = Vec::new();
                    for folder in &work.input {
                        if cancelled.load(Ordering::Acquire)
                            || std::time::Instant::now() >= work.deadline
                        {
                            return;
                        }
                        {
                            let mut active = probing.lock().unwrap_or_else(|e| e.into_inner());
                            // Another snapshot can differ by a single recording
                            // version. Never wait for or reuse its physical proof.
                            if !folder.needs_probe(&active) {
                                missing.push(folder.clone());
                                continue;
                            }
                            active.insert(folder.path.clone(), folder.key.clone());
                        }
                        if let Some(gate) = pause.take_if(|gate| gate.chat == folder.id) {
                            let _ = gate.started.send(());
                            let _ = gate.resume.recv_timeout(std::time::Duration::from_secs(30));
                        }
                        let verified = !cancelled.load(Ordering::Acquire)
                            && std::time::Instant::now() < work.deadline
                            && folder_key(Path::new(&folder.path))
                                .is_ok_and(|key| key == folder.key);
                        probing
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&folder.path);
                        if !verified {
                            missing.push(folder.clone());
                        }
                    }
                    if cancelled.load(Ordering::Acquire)
                        || std::time::Instant::now() >= work.deadline
                    {
                        return;
                    }
                    *work.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(missing);
                    work.ready.notify_all();
                });
            let Ok(job) = job else {
                return Ok((folders, Vec::new()));
            };
            workers.push(FolderWorker {
                job,
                scan: scan.clone(),
            });
            scan
        };
        drop(workers);
        let answer = scan.answer.lock().unwrap_or_else(|e| e.into_inner());
        let (answer, _) = scan
            .ready
            .wait_timeout_while(
                answer,
                scan.deadline
                    .saturating_duration_since(std::time::Instant::now()),
                |r| r.is_none(),
            )
            .unwrap_or_else(|e| e.into_inner());
        let result = answer.clone();
        drop(answer);
        if result.is_some() {
            // The worker has finished all filesystem access. A subsequent
            // Recheck must start a new scan even before the thread exits.
            let mut workers = self.workers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(index) = workers
                .iter()
                .position(|w| std::sync::Arc::ptr_eq(&w.scan, &scan))
            {
                let _ = workers.swap_remove(index).job.join();
            }
        }
        let current = open_folders(store)?;
        if current != folders
            || self.cancelled.load(Ordering::Acquire)
            || std::time::Instant::now() >= scan.deadline
        {
            return Ok((current, Vec::new()));
        }
        let Some(held) = result else {
            return Ok((folders, Vec::new()));
        };
        let verified = folders
            .into_iter()
            .filter(|row| !held.contains(row))
            .collect();
        Ok((held, verified))
    }
}

pub(crate) fn check_folders(store: &Store) -> Result<()> {
    let folders = {
        let db = store.lock()?;
        let mut query = db.prepare("SELECT folder,folder_key FROM chats WHERE state!='closed'")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (path, key) in folders {
        ensure!(
            folder_key(Path::new(&path)).is_ok_and(|actual| actual == key),
            "A chat folder moved or changed identity. Close that chat before continuing."
        );
    }
    Ok(())
}

pub(super) fn safe_path(path: &Path) -> Result<&str> {
    let s = path
        .to_str()
        .context("Choose a folder with a valid UTF-8 path.")?;
    ensure!(
        path.is_absolute() && s.len() <= 4096 && !s.chars().any(char::is_control),
        "Choose a shorter absolute folder path without control characters."
    );
    Ok(s)
}

fn repository(path: &Path) -> Result<Option<crate::workspace::RepositoryInfo>> {
    for parent in path.ancestors() {
        let git = parent.join(".git");
        match fs::symlink_metadata(&git) {
            Ok(meta) => {
                ensure!(
                    meta.is_dir(),
                    "Linked worktrees and aliased Git controls cannot be used for Chat."
                );
                let repo = crate::workspace::inspect_for_registration(parent)?;
                ensure!(
                    repo.common_directory == git,
                    "Shared Git controls cannot be used for Chat."
                );
                return Ok(Some(repo));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(None)
}

pub(super) fn private_folder(home: &Path, id: &str) -> Result<PathBuf> {
    let base = home.join("AgentPane Chats");
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    if !base.try_exists()? {
        builder.create(&base)?;
    }
    let meta = fs::symlink_metadata(&base)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "The general chat folder must be private and owned by you."
    );
    let path = base.join(id);
    builder.create(&path)?;
    Ok(path)
}

pub(super) fn scratch_folder(app: &Application, home: &Path, id: &str) -> Result<PathBuf> {
    let base = home.join("AgentPane Chats");
    ensure!(
        !overlap(&base, &app.paths.root)
            && (!base.try_exists()? || fs::symlink_metadata(&base)?.is_dir())
            && repository(&base)?.is_none(),
        "The general chat folder must be separate from projects and app storage."
    );
    private_folder(home, id)
}

pub(super) fn outside_app_storage(folder: &Path) -> Result<()> {
    for ancestor in folder.ancestors() {
        ensure!(
            !ancestor.join("state/agentpane.sqlite3").try_exists()?
                && !ancestor.join("run/instance.json").try_exists()?,
            "Choose a folder outside AgentPane data and control directories."
        );
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SessionMode {
    Terminal,
    Print,
}

pub(super) struct Launch {
    pub mode: SessionMode,
    pub profile: super::protocol::Profile,
    pub project: Option<(String, ProjectReview)>,
    pub session_id: uuid::Uuid,
    pub image: ExecutableFingerprint,
    pub home: PathBuf,
    pub folder: PathBuf,
    pub key: String,
    pub repository: Option<String>,
    pub policy: String,
    pub boot: String,
    // Present only for a personal interactive terminal.
    pub native: Option<super::native::Native>,
}

pub(super) fn deny_roots(profile: &mut String, folder: &Path, guarded: Vec<PathBuf>) -> Result<()> {
    for path in guarded {
        if path.try_exists()? {
            ensure!(
                path.canonicalize()? == path,
                "A protected folder has an alias. Check storage before opening Chat."
            );
        }
        ensure!(
            !overlap(folder, &path),
            "Chat cannot use an AgentPane data, control or support folder."
        );
        let path = serde_json::to_string(safe_path(&path)?)?;
        profile.push_str(&format!("(deny file-read* file-write* (subpath {path}))\n"));
    }
    Ok(())
}

pub(super) fn check_policy_size(profile: &str) -> Result<()> {
    ensure!(
        profile.len() <= 64 * 1024,
        "Too many protected folders to start a safe chat."
    );
    Ok(())
}

pub(super) fn policy(
    app: &Application,
    home: &Path,
    folder: &Path,
    repo: Option<&crate::workspace::RepositoryInfo>,
    mode: SessionMode,
) -> Result<String> {
    let mut guarded = vec![
        app.paths.root.clone(),
        app.paths.socket_dir.clone(),
        crate::database::default_backup_root(&app.paths)?,
        std::env::current_exe()?.canonicalize()?,
        PathBuf::from("/Applications/AgentPane.app"),
    ];
    let (owner, _, _) = crate::service::owner_identity()?;
    for base in [owner.as_path(), home] {
        // Only terminal Chat may use the Mac sign-in folder.
        if mode == SessionMode::Print {
            guarded.push(base.join("Library/Keychains"));
        }
        ensure!(
            !overlap(folder, &base.join("Library/Keychains")),
            "Choose a separate chat folder."
        );
        for name in [
            "Library/Application Support/AgentPane",
            "Library/Caches/AgentPane",
            "Library/Logs/AgentPane",
            "Library/LaunchAgents",
            "Applications/AgentPane.app",
            ".ssh",
            ".aws",
            ".codex",
            ".claude/skills/trip-explorer-workflow",
        ] {
            guarded.push(base.join(name));
        }
    }
    let mut roots = std::collections::BTreeSet::new();
    crate::service::ownership::backup_directories(
        &owner,
        &app.paths,
        &mut roots,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )?;
    guarded.extend(roots);
    let mut profile = String::from(
        r##"(version 1)
(allow default)
(deny network-outbound (remote unix-socket (regex #"/(control|role)[.]sock$")))
(deny file-read* file-write* (regex #"^/(private/)?tmp/agentpane-[0-9a-f]+/")
    (regex #"/(AgentPane[.]app|[.]agentpane|[.]trip|trip-explorer-workflow|Application Support/AgentPane|hooks/v1)(/|$)")
    (regex #"/(state/agentpane[.]sqlite3|run/instance[.](json|lock)|agentpane[.]jsonl|database[.]sqlite3|transcripts/|artifacts/)"))
(deny file-write* (regex #"/([.]git|AGENTS[.]md|CLAUDE[.]md)(/|$)"))
"##,
    );
    deny_roots(&mut profile, folder, guarded)?;
    if let Some(repo) = repo {
        let path = serde_json::to_string(safe_path(&repo.common_directory)?)?;
        profile.push_str(&format!("(deny file-write* (subpath {path}))\n"));
    }
    check_policy_size(&profile)?;
    Ok(profile)
}

pub(super) fn validate_title(title: &str) -> Result<()> {
    ensure!(
        !title.trim().is_empty()
            && title.len() <= 512
            && title.chars().count() <= 200
            && !title.chars().any(char::is_control),
        Refused(
            "Enter a title without control characters, up to 200 characters and 512 UTF-8 bytes."
        )
    );
    Ok(())
}

impl ProjectReview {
    pub(super) fn require_current(&self, db: &Connection, id: &str) -> Result<()> {
        self.require_project(db, id, None)
    }

    pub(super) fn require_project(
        &self,
        db: &Connection,
        id: &str,
        chat: Option<&str>,
    ) -> Result<()> {
        // Only an already-open chat can outlive the reviewed settings revision.
        let matches = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id=?1 AND p.internal_purpose IS NULL
             AND p.repository_path=?3 AND p.repository_identity=?4
             AND ((p.version=?2 AND p.display_name=?5) OR EXISTS(
                 SELECT 1 FROM chats c WHERE c.id=?6 AND c.state='open' AND c.project_id=p.id
                 AND c.folder=p.repository_path AND c.repository_identity=p.repository_identity
                 AND c.keyboard_requested=1)))",
            params![
                id,
                self.version,
                self.repository_path,
                self.repository_identity,
                self.display_name,
                chat
            ],
            |r| r.get::<_, bool>(0),
        )?;
        ensure!(
            matches,
            Refused("The project or its folder changed. Review it again before opening Chat.")
        );
        Ok(())
    }
}

pub(super) fn prepare(app: &Application, cmd: &Command, id: &str) -> Result<Launch> {
    let Command::Open {
        profile,
        project_id,
        project_review,
        path,
        allow_limited: true,
        text_only: true,
        ..
    } = cmd
    else {
        anyhow::bail!("Expected Open")
    };
    let image = eligible(&app.store)?;
    let home = checked_home(app)?;
    let (folder, project) = match (project_id, path) {
        (Some(id), None) => {
            let review = project_review.as_ref().context("Missing project review.")?;
            review.require_current(&*app.store.lock()?, id)?;
            (
                PathBuf::from(&review.repository_path),
                Some(review.repository_identity.clone()),
            )
        }
        (None, Some(path)) => (PathBuf::from(path), None),
        (None, None) => (scratch_folder(app, &home, id)?, None),
        _ => anyhow::bail!("Choose one project or one folder."),
    };
    safe_path(&folder)?;
    let key = folder_key(&folder)?;
    outside_app_storage(&folder)?;
    ensure!(
        !folder.components().any(|c| matches!(
            c.as_os_str().to_str(),
            Some(
                ".git"
                    | ".trip"
                    | ".agentpane"
                    | "AgentPane.app"
                    | "trip-explorer-workflow"
                    | "transcripts"
                    | "artifacts"
            )
        )),
        "Choose a folder outside task controls."
    );
    let repo = repository(&folder)?;
    let identity = repo.as_ref().map(|r| r.identity.clone());
    if let Some(project) = project {
        ensure!(
            identity.as_ref() == Some(&project) && repo.as_ref().is_some_and(|r| r.root == folder),
            "The project folder changed. Check its registration."
        );
    }
    let mode = SessionMode::Terminal;
    let policy = policy(app, &home, &folder, repo.as_ref(), mode)?;
    Ok(Launch {
        mode,
        profile: profile.clone(),
        project: project_id.clone().zip(project_review.clone()),
        session_id: uuid::Uuid::new_v4(),
        image,
        home,
        folder,
        key,
        repository: identity,
        policy,
        boot: crate::supervisor::system_boot_identity()?,
        native: None,
    })
}

pub(super) fn checked_home(app: &Application) -> Result<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").context("Missing CLI home")?);
    folder_key(&home)?;
    ensure!(
        fs::metadata(&home)?.uid() == unsafe { libc::geteuid() }
            && !home.starts_with(&app.paths.root),
        "Chat needs a separate, locally owned home folder."
    );
    Ok(home)
}

impl Launch {
    pub(super) fn project_id(&self) -> Option<&str> {
        match &self.native {
            Some(native) => native
                .binding
                .location
                .project
                .as_ref()
                .map(|project| project.id.as_str()),
            None => self.project.as_ref().map(|(id, _)| id.as_str()),
        }
    }

    pub(super) fn check_input(&self, app: &Application) -> Result<()> {
        if let Some(native) = &self.native {
            return native.check_input(app, self);
        }
        ensure!(
            app.dispatch_enabled()
                && !app.is_draining()
                && folder_key(&self.folder)? == self.key
                && eligible(&app.store)? == self.image,
            "The chat folder, executable or service changed. Close this chat."
        );
        Ok(())
    }
    pub(super) fn revalidate(&self, app: &Application) -> Result<()> {
        if let Some(native) = &self.native {
            return native.revalidate(app, self);
        }
        self.check_input(app)?;
        let repo = repository(&self.folder)?;
        ensure!(
            repo.as_ref().map(|r| &r.identity) == self.repository.as_ref()
                && (self.project.is_none() || repo.as_ref().is_some_and(|r| r.root == self.folder))
                && policy(app, &self.home, &self.folder, repo.as_ref(), self.mode)? == self.policy,
            "The chat protections changed. Close this chat."
        );
        Ok(())
    }

    pub(super) fn check_lease(&self, db: &Connection, id: &str) -> Result<()> {
        if let Some((project, review)) = &self.project {
            review.require_project(db, project, Some(id))?;
        }
        if let Some(native) = &self.native {
            native.binding.location.require_registered(db, id)?;
        }
        let reserved = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?1 AND state IN ('opening','open')
             AND keyboard_requested=?7 AND folder=?2
             AND folder_key=?3 AND repository_identity IS ?4 AND project_id IS ?5 AND boot=?6)",
            params![
                id,
                safe_path(&self.folder)?,
                self.key,
                self.repository,
                self.project_id(),
                self.boot,
                self.mode == SessionMode::Terminal
            ],
            |r| r.get::<_, bool>(0),
        )?;
        ensure!(
            reserved,
            Refused("The chat folder reservation changed. Review it again.")
        );
        // An admitted native terminal shares Git with separate worktrees, so
        // their own captures do not conflict with its folder.
        lease(db, id, self.native.is_some())
    }
}

pub(super) fn check_lease(db: &Connection, id: &str) -> Result<()> {
    lease(db, id, false)
}

fn lease(db: &Connection, id: &str, admitted_native: bool) -> Result<()> {
    let conflict:bool=db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats c JOIN chats other ON other.id!=c.id AND other.state!='closed'
               WHERE c.id=?1 AND (c.folder_key=other.folder_key OR c.repository_identity=other.repository_identity
                OR instr(c.folder||'/',other.folder||'/')=1 OR instr(other.folder||'/',c.folder||'/')=1))
             OR EXISTS(SELECT 1 FROM chat_project_leases l JOIN delivery_holds r ON
                (r.repository_identity=l.repository_identity OR r.project_id=l.project_id OR r.repository_identity IS NULL)
               WHERE l.chat_id=?1)
             OR EXISTS(SELECT 1 FROM chats c JOIN delivery_holds h ON h.repository_identity=c.repository_identity
               WHERE c.id=?1 AND c.state!='closed')
             OR EXISTS(SELECT 1 FROM chat_project_leases l JOIN tasks t ON t.project_id=l.project_id
               JOIN attempts a ON a.task_id=t.id JOIN checkout_mutations m ON m.attempt_id=a.id
               WHERE l.chat_id=?1 AND (?2=0 OR EXISTS(SELECT 1 FROM chat_blocked_attempts b
                 WHERE b.chat_id=?1 AND b.attempt_id=a.id)))
             OR EXISTS(SELECT 1 FROM chat_project_leases l JOIN projects p ON p.id=l.project_id
               WHERE l.chat_id=?1 AND p.internal_purpose IS NOT NULL)
             OR EXISTS(SELECT 1 FROM chat_blocked_attempts b WHERE b.chat_id=?1 AND (
                EXISTS(SELECT 1 FROM occupied_claims c WHERE c.attempt_id=b.attempt_id
                    AND c.state IN ('reserved','launching','running','unknown','stopping'))
                OR EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=b.attempt_id AND state='issued')
                OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=b.attempt_id
                    AND status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                OR EXISTS(SELECT 1 FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
                    WHERE g.attempt_id=b.attempt_id AND (s.status NOT IN ('exited','launch_failed')
                    OR (s.status='exited' AND coalesce(json_extract(s.exit_json,'$.process_group_quiescent'),0)!=1)
                    OR EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=s.id
                        AND i.state NOT IN ('exited','proven_nondelivery'))))))
             OR EXISTS(SELECT 1 FROM workspaces w JOIN chats c ON c.id=?1 WHERE
               (instr(c.folder||'/',w.path||'/')=1 OR instr(w.path||'/',c.folder||'/')=1)
               AND (NOT EXISTS(SELECT 1 FROM projects p WHERE p.repository_path=w.path)
                 OR EXISTS(SELECT 1 FROM occupied_claims a WHERE a.attempt_id=w.attempt_id
                   AND a.state IN ('reserved','launching','running','unknown','stopping'))))",
             params![id,admitted_native],|r|r.get(0))?;
    ensure!(
        !conflict,
        Refused("This folder conflicts with another chat, a task workspace, an Original folder run, active work or a pending delivery. Choose another folder or resolve the conflict first.")
    );
    Ok(())
}
