use super::{launch, protection, recording, sessions};
use crate::{mobile::receipts::Job, operations::Application, supervisor};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{ErrorKind, Read, Write},
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::MutexGuard,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Serialize)]
pub(crate) struct Exchange {
    pub message: String,
    pub reply: String,
}

#[derive(Default, Clone)]
pub(crate) struct Conversation {
    pub epoch: Uuid,
    pub turns: Vec<Exchange>,
    pub interrupted: bool,
}

#[derive(Default)]
pub(crate) struct Conversations {
    grant: String,
    projects: HashMap<String, Conversation>,
    running: HashSet<String>,
    finished: HashMap<String, Completion>,
}

// One non-message record per shared project. The job publishes this only
// after its work returns and the print group is gone or never launched.
struct Completion {
    id: String,
    hash: String,
    epoch: Uuid,
    turns: usize,
    interrupted: bool,
}

pub(crate) fn remember_exit(job: &Job) {
    if let Ok(mut state) = memory(&job.app) {
        if state.grant == job.scope.grant {
            let project = &job.intent.key.project;
            let (epoch, turns, interrupted) = state
                .projects
                .get(project)
                .map(|c| (c.epoch, c.turns.len(), c.interrupted))
                .unwrap_or_default();
            state.finished.insert(
                project.clone(),
                Completion {
                    id: job.intent.id.clone(),
                    hash: job.intent.hash.clone(),
                    epoch,
                    turns,
                    interrupted,
                },
            );
        }
    }
}

pub(crate) fn finished(
    app: &Application,
    grant: &str,
    project: &str,
    id: &str,
    hash: &str,
    current: &Conversation,
) -> Result<bool> {
    let state = memory(app)?;
    Ok(state.grant == grant
        && state.finished.get(project).is_some_and(|proof| {
            proof.id == id
                && proof.hash == hash
                && proof.epoch == current.epoch
                && proof.turns == current.turns.len()
                && proof.interrupted == current.interrupted
        }))
}

fn memory(app: &Application) -> Result<MutexGuard<'_, Conversations>> {
    app.chats
        .conversations
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat unavailable"))
}

// Called only while the foundation holds the current grant. A new pairing
// cannot look up any previous project, even on the same service boot.
pub(crate) fn history(app: &Application, grant: &str, project: &str) -> Result<Conversation> {
    let mut memory = memory(app)?;
    if memory.grant != grant {
        memory.projects.clear();
        memory.finished.clear();
        memory.grant = grant.into();
    }
    Ok(memory.projects.get(project).cloned().unwrap_or_default())
}

pub(crate) fn replace(job: &Job, conversation: Conversation) -> Result<()> {
    let mut memory = memory(&job.app)?;
    ensure!(memory.grant == job.scope.grant, "Pairing changed");
    memory
        .projects
        .insert(job.intent.key.project.clone(), conversation);
    Ok(())
}

pub(super) fn stopping(app: &Application, id: &str) -> Result<bool> {
    Ok(memory(app)?.running.contains(id))
}

pub(crate) fn capacity(db: &Connection) -> Result<bool> {
    Ok(super::active(db)? < recording::settings(db)?.open_limit
        && !crate::workflow::start::restore_held(db)?)
}

pub(crate) fn eligible(app: &Application) -> bool {
    app.dispatch_enabled()
        && protection::eligible(&app.store).is_ok()
        && protection::checked_home(app).is_ok()
}

pub(crate) fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= limit
        && !text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

fn outside_repository(path: &Path) -> Result<()> {
    for parent in path.ancestors() {
        for name in [".git", "state/agentpane.sqlite3", "run/instance.json"] {
            match fs::symlink_metadata(parent.join(name)) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                _ => anyhow::bail!("Chat needs a separate private folder"),
            }
        }
    }
    Ok(())
}

struct Folder {
    path: std::path::PathBuf,
    key: String,
    held: bool,
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Never recursively remove content placed by another process.
        if self.held {
            return;
        }
        if !protection::folder_key(&self.path).is_ok_and(|key| key == self.key)
            || fs::remove_dir(&self.path).is_err()
        {
            tracing::warn!("Could not remove the empty mobile chat folder");
        }
    }
}

fn print_policy(app: &Application, home: &Path, folder: &Path) -> Result<String> {
    outside_repository(folder)?;
    let mut policy = protection::policy(app, home, folder, None, protection::SessionMode::Print)?;
    // No helper processes may survive a print turn. The working directory
    // stays empty, even when the CLI would normally create project files.
    policy.push_str("(deny process-fork)\n");
    policy.push_str(&format!(
        "(deny file-write* (subpath {}))\n",
        serde_json::to_string(folder)?
    ));
    ensure!(policy.len() <= 64 * 1024, "Sandbox too large");
    Ok(policy)
}

fn profile_id(profile: &super::protocol::Profile) -> String {
    format!("print-v1/{}/{}", profile.model, profile.effort)
}

pub(crate) fn profile() -> serde_json::Value {
    let selected = super::protocol::Profile::default();
    serde_json::json!({"id":profile_id(&selected),"model":selected.model,"effort":selected.effort})
}

fn check_profile(selected: &super::protocol::Profile, reviewed: &str) -> Result<()> {
    ensure!(
        selected == &super::protocol::Profile::default() && reviewed == profile_id(selected),
        "Chat profile changed"
    );
    Ok(())
}

fn plan(app: &Application) -> Result<(Folder, protection::Launch)> {
    protection::check_folders(&app.store)?;
    let image = protection::eligible(&app.store)?;
    let home = protection::checked_home(app)?;
    let base = home.join("AgentPane Chats");
    ensure!(
        !protection::overlap(&base, &app.paths.root),
        "Invalid chat folder"
    );
    outside_repository(&base)?;
    let session_id = Uuid::new_v4();
    let path = protection::private_folder(&home, &session_id.to_string())?;
    let folder = Folder {
        key: protection::folder_key(&path)?,
        path,
        held: false,
    };
    let plan = protection::Launch {
        mode: protection::SessionMode::Print,
        profile: Default::default(),
        project: None,
        session_id,
        image,
        key: folder.key.clone(),
        policy: print_policy(app, &home, &folder.path)?,
        home,
        folder: folder.path.clone(),
        repository: None,
        boot: supervisor::system_boot_identity()?,
        native: None,
    };
    Ok((folder, plan))
}

fn reserve(db: &Connection, plan: &protection::Launch, id: &str, first: bool) -> Result<()> {
    ensure!(capacity(db)?, "Chat limit reached");
    let tx = db.unchecked_transaction()?;
    let folder = plan.folder.to_str().context("Invalid folder")?;
    // Keep the lease in opening so Close works without offering a live terminal.
    if first {
        tx.execute("INSERT INTO chats(id,epoch,title,folder,folder_key,boot,state,reason,paused)
            VALUES(?1,?1,'Mobile conversation',?2,?3,?4,'opening','Mobile turn in progress. No recording.',1)",
            params![id,folder,plan.key,plan.boot])?;
    } else {
        ensure!(
            tx.execute(
                "UPDATE chats SET folder=?2,folder_key=?3,state='opening',version=version+1,
            reason='Mobile turn in progress. No recording.' WHERE id=?1 AND epoch=?1 AND boot=?4
            AND state='closed' AND project_id IS NULL AND keyboard_requested=0",
                params![id, folder, plan.key, plan.boot]
            )? == 1,
            "Chat changed"
        );
        tx.execute("DELETE FROM chat_members WHERE chat_id=?1", [id])?;
    }
    plan.check_lease(&tx, id)?;
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM chat_project_leases WHERE chat_id=?1)",
            [id],
            |r| r.get::<_, bool>(0)
        )?,
        "Folder overlaps a project"
    );
    tx.execute(
        "UPDATE chat_settings SET version=version+1 WHERE singleton=1",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

fn pipes(command: &mut Command) -> &mut Command {
    command
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
}

struct PrintChild {
    child: Child,
    group: i32,
    reaped: bool,
}

impl PrintChild {
    fn spawn(command: &mut Command) -> Result<Self> {
        let child = pipes(command).spawn()?;
        let group = child.id() as i32;
        Ok(Self {
            child,
            group,
            reaped: false,
        })
    }

    fn owns_group(&self) -> bool {
        self.group > 1 && unsafe { libc::getpgid(self.group) } == self.group
    }

    fn stop(&mut self) -> Result<()> {
        if !self.reaped {
            // Only this owner can reap the leader. Never signal a reused group.
            if self.owns_group() {
                unsafe {
                    libc::kill(-self.group, libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
            self.child.wait()?;
            self.reaped = true;
        }
        ensure!(
            unsafe { libc::kill(-self.group, 0) } < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
            "Chat group still present"
        );
        Ok(())
    }
}

impl Drop for PrintChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.stop();
        }
    }
}

fn nonblocking(pipe: &impl AsRawFd) -> Result<()> {
    let fd = pipe.as_raw_fd();
    // Each pipe is exclusively owned by this worker until it closes.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "Cannot supervise chat pipe"
    );
    Ok(())
}

fn opening(db: &Connection, id: &str) -> Result<()> {
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?1 AND state='opening')",
            [id],
            |r| r.get::<_, bool>(0)
        )?,
        "Chat closed"
    );
    Ok(())
}

fn exchange(
    job: &Job,
    id: &str,
    plan: &protection::Launch,
    process: &mut PrintChild,
    mut prompt: &[u8],
    started: impl FnOnce() -> Result<()>,
) -> Result<String> {
    let pid = process.child.id();
    let birth = supervisor::paired_generation_start(pid)?;
    let marker = supervisor::native_start_marker(pid)?;
    job.handoff(|db| {
        plan.check_lease(db, id)?;
        ensure!(process.owns_group(), "Chat group changed");
        db.execute(
            "INSERT INTO chat_members(chat_id,pid,marker,pgid,leader) VALUES(?1,?2,?3,?4,1)",
            params![id, pid, marker, process.group],
        )?;
        Ok(())
    })?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while supervisor::process_executable_path(pid)? != plan.image.canonical_path {
        job.check()?;
        ensure!(Instant::now() < deadline, "Claude did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let input = process.child.stdin.as_mut().context("Missing input")?;
    let mut output = process.child.stdout.take().context("Missing output")?;
    nonblocking(input)?;
    nonblocking(&output)?;
    plan.check_input(&job.app)?;
    ensure!(
        print_policy(&job.app, &plan.home, &plan.folder)? == plan.policy,
        "Protection changed"
    );
    let mut begin = Some(started);
    while !prompt.is_empty() {
        job.check()?;
        let written = job.handoff(|db| {
            plan.check_lease(db, id)?;
            ensure!(
                supervisor::paired_generation_start(pid)? == birth
                    && unsafe { libc::getpgid(pid as i32) } == pid as i32
                    && supervisor::process_executable_path(pid)? == plan.image.canonical_path,
                "Claude changed"
            );
            if let Some(start) = begin.take() {
                start()?;
            }
            match input.write(prompt) {
                Ok(0) => anyhow::bail!("Input closed"),
                Ok(n) => Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(0),
                Err(e) => Err(e.into()),
            }
        })?;
        prompt = &prompt[written..];
        if written == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    job.handoff(|db| {
        opening(db, id)?;
        drop(process.child.stdin.take());
        Ok(())
    })?;
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    let mut verify = Instant::now();
    loop {
        job.check()?;
        if verify <= Instant::now() {
            opening(&*job.app.store.lock()?, id)?;
            plan.check_input(&job.app)?;
            verify = Instant::now() + Duration::from_millis(500);
        }
        match output.read(&mut buffer) {
            Ok(0) => {
                if let Some(status) = process.child.try_wait()? {
                    process.reaped = true;
                    ensure!(status.success(), "Claude failed");
                    return parse(&bytes);
                }
            }
            Ok(n) => {
                ensure!(bytes.len() + n <= 128 * 1024, "Reply too large");
                bytes.extend_from_slice(&buffer[..n]);
                continue;
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

pub(crate) fn parse(bytes: &[u8]) -> Result<String> {
    #[derive(Deserialize)]
    struct Reply {
        r#type: String,
        subtype: String,
        is_error: bool,
        result: String,
    }
    let reply: Reply = serde_json::from_slice(bytes)?;
    ensure!(
        reply.r#type == "result"
            && reply.subtype == "success"
            && !reply.is_error
            && valid_text(&reply.result, 8192),
        "Claude response unavailable"
    );
    Ok(reply.result)
}

fn print_arguments(command: &mut Command, selected: &super::protocol::Profile) {
    command.args([
        "--print",
        "--output-format",
        "json",
        "--safe-mode",
        "--no-session-persistence",
        "--tools",
        "",
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--setting-sources",
        "",
        "--disable-slash-commands",
        "--model",
        &selected.model,
        "--effort",
        &selected.effort,
    ]);
}

pub(crate) fn run(
    job: &Job,
    epoch: Uuid,
    first: bool,
    reviewed_profile: &str,
    prompt: &[u8],
    started: impl FnOnce() -> Result<()>,
) -> Result<String> {
    let app = &job.app;
    let id = epoch.to_string();
    let (mut folder, plan) = plan(app)?;
    let mut command = launch::sandbox(&plan, false)?;
    print_arguments(&mut command, &plan.profile);
    let mut child = None;
    let result = (|| {
        let _admission = app
            .chats
            .admission
            .try_lock()
            .map_err(|_| anyhow::anyhow!("Chat busy"))?;
        let _intake = app
            .intake_lock
            .lock()
            .map_err(|_| anyhow::anyhow!("Service busy"))?;
        plan.check_input(app)?;
        job.handoff(|db| {
            check_profile(&plan.profile, reviewed_profile)?;
            reserve(db, &plan, &id, first)?;
            memory(app)?.running.insert(id.clone());
            job.chat_spawning();
            child = Some(PrintChild::spawn(&mut command)?);
            ensure!(
                child.as_ref().is_some_and(PrintChild::owns_group),
                "Chat needs its own process group"
            );
            Ok(())
        })?;
        drop(_intake);
        drop(_admission);
        exchange(
            job,
            &id,
            &plan,
            child.as_mut().context("Missing child")?,
            prompt,
            started,
        )
    })();
    let quiet = child.as_mut().is_none_or(|process| process.stop().is_ok());
    if quiet {
        job.chat_stopped();
    }
    let registered = memory(app)?.running.remove(&id);
    if registered {
        folder.held = true;
        if !quiet {
            sessions::hold_interrupted(&app.store, &id)?;
            anyhow::bail!("Chat exit unverified");
        }
        app.store.lock()?.execute(
            "UPDATE chats SET state='closed',version=version+1,
            reason='Mobile turn ended. No recording.' WHERE id=?1 AND epoch=?1",
            [&id],
        )?;
        folder.held = false;
    }
    result
}

#[cfg(test)]
#[test]
fn reviewed_profile_matches_print_argv() -> Result<()> {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../contracts/mobile/v1/examples.json"))?;
    let mut cli = Command::new("/bin/echo");
    print_arguments(&mut cli, &Default::default());
    let actual = String::from_utf8(cli.output()?.stdout)?;
    let shown = profile();
    assert_eq!(shown, fixture["chatProfile"]);
    let reviewed = shown["id"].as_str().unwrap();
    check_profile(&Default::default(), reviewed)?;
    assert!(check_profile(&Default::default(), "old").is_err());
    for desktop in super::protocol::Profile::choices().iter().skip(1) {
        assert!(check_profile(desktop, reviewed).is_err());
        assert!(check_profile(desktop, &profile_id(desktop)).is_err());
        assert_eq!(profile(), shown);
    }
    assert!(actual.trim_end().ends_with(&format!(
        "--model {} --effort {}",
        shown["model"].as_str().unwrap(),
        shown["effort"].as_str().unwrap()
    )));
    Ok(())
}

#[cfg(test)]
#[test]
fn piped_child_has_private_group_and_is_reaped() -> Result<()> {
    let mut process = PrintChild::spawn(&mut Command::new("/bin/cat"))?;
    assert_eq!(process.group, process.child.id() as i32);
    assert_ne!(process.group, unsafe { libc::getpgrp() });
    process.stop()?;
    assert!(process.reaped);
    Ok(())
}

#[cfg(test)]
#[test]
fn next_turn_reuses_only_a_closed_conversation_without_old_members() -> Result<()> {
    let store = crate::store::Store::open(Path::new(":memory:"))?;
    let db = store.lock()?;
    let mut launch = protection::Launch {
        mode: protection::SessionMode::Print,
        profile: Default::default(),
        project: None,
        session_id: Uuid::new_v4(),
        image: serde_json::from_value(serde_json::json!({
            "canonical_path":"/fixture", "device":1, "inode":1, "bytes":0,
            "modified_seconds":0, "modified_nanos":0
        }))?,
        home: "/private-chat".into(),
        folder: "/private-chat/one".into(),
        key: "1:1".into(),
        repository: None,
        policy: String::new(),
        boot: "fixture".into(),
        native: None,
    };
    reserve(&db, &launch, "conversation", true)?;
    assert!(reserve(&db, &launch, "conversation", false).is_err());
    db.execute(
        "INSERT INTO chat_members VALUES('conversation',123,'old',123,1)",
        [],
    )?;
    db.execute("UPDATE chats SET state='closed'", [])?;
    launch.folder = "/private-chat/two".into();
    launch.key = "1:2".into();
    reserve(&db, &launch, "conversation", false)?;
    let counts: (i64, i64, i64) = db.query_row(
        "SELECT count(*),(SELECT count(*) FROM chat_members),(SELECT count(*) FROM chat_output)
         FROM chats WHERE title='Mobile conversation' AND project_id IS NULL",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(counts, (1, 0, 0));
    db.execute("UPDATE chats SET keyboard_requested=1", [])?;
    assert!(launch.check_lease(&db, "conversation").is_err());
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn print_policy_protects_both_keychain_folders() -> Result<()> {
    let (root, app, ..) = crate::server::web_operation_tests::server_test_application();
    let home = Path::new("/synthetic-cli-home");
    let profile = print_policy(&app, home, &home.join("separate-chat"))?;
    let (owner, _, _) = crate::service::owner_identity()?;
    for base in [owner.as_path(), home] {
        let keychain = serde_json::to_string(&base.join("Library/Keychains"))?;
        assert!(profile.contains(&format!(
            "(deny file-read* file-write* (subpath {keychain}))"
        )));
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
