use super::reservation::{self, digest};
use super::{inspect_for_registration, read_only_git_command, RepositoryInfo};
use crate::store::Store;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const MAX_FILE: u64 = 64 * 1024;
pub(super) const OUTPUT: &str = "local.properties";
pub(super) const SCRIPT_INPUT: &str = "script/setup.sh";
const SETUP: &str = "./setup.sh";

pub(crate) fn valid_approval(value: &Value) -> bool {
    value.as_object().is_some_and(|body| {
        body.len()
            == 7 + usize::from(body.contains_key("starting_branch"))
                + usize::from(body.contains_key("edits"))
                + usize::from(body.get("allow_commit_hooks").is_some_and(|v| v == true))
    }) && value.get("allow_commit_hooks").is_none_or(|v| v == true)
        && value.get("edits").is_none_or(|v| {
            serde_json::from_value::<Vec<crate::domain::WorkspaceEdit>>(v.clone())
                .is_ok_and(|edits| super::overlay::valid(&edits))
        })
        && value["review_key"]
            .as_str()
            .is_some_and(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && value["files"].as_array().is_some_and(|files| {
            files.len() <= 8
                && files
                    .iter()
                    .all(|file| file.as_str().is_some_and(valid_name))
        })
        && value["commands"].as_array().is_some_and(|commands| {
            commands.is_empty() || (commands.len() == 1 && commands[0] == SETUP)
        })
}

#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct CopyInput {
    pub(super) path: String,
    pub(super) bytes: u64,
    pub(super) digest: String,
    device: u64,
    inode: u64,
    mode: u32,
    modified: (i64, i64),
}

impl CopyInput {
    fn matches(&self, meta: &fs::Metadata) -> bool {
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.dev() == self.device
            && meta.ino() == self.inode
            && meta.mode() == self.mode
            && meta.len() == self.bytes
            && (meta.mtime(), meta.mtime_nsec()) == self.modified
    }
}

pub(super) fn identities_current(repo: &RepositoryInfo, files: &[CopyInput]) -> bool {
    files.iter().all(|file| {
        fs::symlink_metadata(repo.root.join(&file.path)).is_ok_and(|meta| file.matches(&meta))
    })
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !name.starts_with('-')
        && !name.ends_with('.')
        && safe_label(name)
        && (matches!(name, ".env" | "local.properties")
            || name.starts_with(".env.")
            || name.ends_with(".local")
            || name.ends_with(".txt"))
}

pub(crate) fn safe_label(text: &str) -> bool {
    !text.chars().any(char::is_control)
        && !text.contains("://")
        && !text.split_whitespace().any(|part| part.starts_with('/'))
        && crate::diagnostics::sanitize_value(json!(text)) == text
}

fn ignored(root: &Path, name: &str) -> Result<bool> {
    ignored_with(read_only_git_command(root)?, name)
}

fn ignored_with(mut git: Command, name: &str) -> Result<bool> {
    let output = reservation::bounded_status(git.args(["check-ignore", "-v", "--", name]), 65536)?;
    if output.status.code() == Some(1) {
        return Ok(false);
    }
    ensure!(output.status.success(), "Check the project's ignore rules.");
    let line = std::str::from_utf8(&output.stdout)?.trim_end_matches('\n');
    let Some((source, path)) = line.split_once('\t') else {
        return Ok(false);
    };
    let mut fields = source.splitn(3, ':');
    Ok(path == name
        && fields.next() == Some(".gitignore")
        && fields.next().is_some()
        && fields
            .next()
            .is_some_and(|pattern| !pattern.starts_with('!')))
}

fn read_input(root: &Path, name: &str) -> Result<(CopyInput, Vec<u8>)> {
    ensure!(
        valid_name(name),
        "Choose an ignored regular file in the project root without a path prefix."
    );
    let path = root.join(name);
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .context("Check that the selected file is readable and has no links.")?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.nlink() == 1
            && meta.dev() == root.metadata()?.dev()
            && meta.len() > 0
            && meta.len() <= MAX_FILE
            && meta.mode() & 0o7133 == 0
            && path.canonicalize()? == path,
        "Choose a user-owned text file of 1 byte to 64 KiB without links or shared write access."
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == meta.len()
            && !bytes.contains(&0)
            && std::str::from_utf8(&bytes).is_ok_and(|text| text.lines().count() <= 128),
        "Select a stable text file with up to 128 lines and preview again."
    );
    let input = CopyInput {
        path: name.into(),
        bytes: meta.len(),
        digest: digest(&bytes),
        device: meta.dev(),
        inode: meta.ino(),
        mode: meta.mode(),
        modified: (meta.mtime(), meta.mtime_nsec()),
    };
    ensure!(
        input.matches(&fs::symlink_metadata(path)?),
        "The selected file changed during review."
    );
    Ok((input, bytes))
}

// Match complete builtin invocations only. The host supplies the one output descriptor.
fn supported_script(bytes: &[u8], copies: &[CopyInput]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Some(body) = text.strip_prefix("#!/bin/sh\n") else {
        return false;
    };
    if !body.ends_with('\n') || body.contains('\r') || body.lines().count() > 128 {
        return false;
    }
    let mut read = false;
    let mut wrote = false;
    for line in body.lines() {
        if matches!(line, "" | "set -eu" | "umask 077") {
            continue;
        }
        if let Some(name) = line.strip_prefix("IFS= read -r VALUE < ") {
            if !valid_name(name) || !copies.iter().any(|file| file.path == name) {
                return false;
            }
            read = true;
            continue;
        }
        let Some(value) = line
            .strip_prefix("printf '%s\\n' \"")
            .and_then(|s| s.strip_suffix('"'))
        else {
            return false;
        };
        let literal = if read {
            value.strip_suffix("$VALUE").unwrap_or(value)
        } else {
            value
        };
        if value.is_empty()
            || !literal
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" ._-=:/+".contains(&b))
        {
            return false;
        }
        wrote = true;
    }
    wrote
}

fn require_index_match(repo: &RepositoryInfo, revision: &str, path: &str) -> Result<()> {
    let status = reservation::bounded_status(
        read_only_git_command(&repo.root)?.args([
            "diff-index",
            "--cached",
            "--quiet",
            "--no-ext-diff",
            "--no-textconv",
            revision,
            "--",
            path,
        ]),
        4096,
    )?
    .status;
    ensure!(
        status.success(),
        "Restore or commit staged setup and ignore rules before continuing."
    );
    Ok(())
}

fn require_script(
    repo: &RepositoryInfo,
    revision: &str,
    copies: &[CopyInput],
    live: bool,
) -> Result<Vec<u8>> {
    ensure!(
        cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file(),
        "This Mac cannot isolate setup commands. Remove the command and preview again."
    );
    ensure!(super::tree_entry(repo, revision, "setup.sh")?.is_some_and(|v| v.starts_with("100755 blob "))
        && super::tree_entry(repo, revision, OUTPUT)?.is_none()
        && (!live || ignored(&repo.root, OUTPUT)?)
        && copies.iter().all(|file| !file.path.eq_ignore_ascii_case(OUTPUT)),
        "Commit an executable setup.sh and ignore local.properties in .gitignore. Remove local.properties from the copies.");
    let approved = super::committed_guides(&repo.common_directory, revision, &["setup.sh"], 4096)
        .context("Use a committed setup.sh up to 4 KiB.")?
        .pop()
        .context("Commit setup.sh before reviewing it.")?;
    ensure!(supported_script(&approved, copies),
        "Use only read for a selected root file and printf for local.properties. Remove other commands or skip setup.sh.");
    if !live {
        return Ok(approved);
    }
    require_index_match(repo, revision, "setup.sh")?;
    let path = repo.root.join("setup.sh");
    let script = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let meta = script.metadata()?;
    let mut observed = Vec::new();
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o7122 == 0o100
            && meta.dev() == repo.root.metadata()?.dev()
            && meta.uid() == unsafe { libc::geteuid() }
            && path.canonicalize()? == path,
        "Restore the reviewed executable setup script without links."
    );
    script
        .take(approved.len() as u64 + 1)
        .read_to_end(&mut observed)?;
    ensure!(
        observed == approved,
        "Restore the committed setup script or commit and review the changes."
    );
    Ok(approved)
}

fn require_ignore_rules(repo: &RepositoryInfo, revision: &str) -> Result<()> {
    require_index_match(repo, revision, ".gitignore")?;
    let rules = super::committed_guides(
        &repo.common_directory,
        revision,
        &[".gitignore"],
        256 * 1024,
    )
    .context("Commit the project .gitignore rules before selecting private workspace files.")?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(repo.root.join(".gitignore"))?;
    ensure!(
        file.metadata()?.is_file(),
        "Choose a regular project .gitignore file."
    );
    let mut observed = Vec::new();
    file.take(256 * 1024 + 1).read_to_end(&mut observed)?;
    ensure!(rules.first() == Some(&observed),
        "The project ignore rules differ from the commit. Commit or restore them and preview again.");
    Ok(())
}

fn selected_ignore_rules(
    repo: &RepositoryInfo,
    revision: &str,
    files: &[String],
    script: bool,
) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let rules = super::committed_guides(
        &repo.common_directory,
        revision,
        &[".gitignore"],
        256 * 1024,
    )?
    .pop()
    .context("Commit .gitignore on the starting branch.")?;
    let root = std::env::temp_dir()
        .canonicalize()?
        .join(format!("agentpane-ignore-{}", uuid::Uuid::new_v4()));
    ensure!(
        !root.starts_with(&repo.root) && !root.starts_with(&repo.common_directory),
        "Choose a separate temporary folder."
    );
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let result = (|| -> Result<()> {
        fs::write(root.join(".gitignore"), rules)?;
        for path in files
            .iter()
            .map(String::as_str)
            .chain(script.then_some(OUTPUT))
        {
            let mut git = read_only_git_command(&root)?;
            git.env("GIT_DIR", &repo.common_directory)
                .env("GIT_WORK_TREE", &root)
                .env("GIT_INDEX_FILE", root.join("index"));
            ensure!(
                ignored_with(git, path)?,
                "Ignore each private file in the starting branch's committed .gitignore."
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(root)?;
    result
}

pub(super) fn inspect_choices(
    repo: &RepositoryInfo,
    revision: &str,
    files: &[String],
    commands: &[String],
    live: bool,
) -> Result<(Vec<CopyInput>, Option<String>)> {
    ensure!(files.len() <= 8, "Choose up to eight ignored files.");
    let mut seen = BTreeSet::new();
    ensure!(
        files
            .iter()
            .all(|name| valid_name(name) && seen.insert(name.to_ascii_lowercase())),
        "Choose each supported project-root file only once."
    );
    ensure!(
        commands.is_empty() || (commands.len() == 1 && commands[0] == SETUP),
        "Only ./setup.sh is supported. Remove arguments and other commands."
    );
    if !commands.is_empty() || !files.is_empty() {
        if live || !files.is_empty() {
            require_ignore_rules(repo, &repo.head)?;
        }
        if !live {
            selected_ignore_rules(repo, revision, files, !commands.is_empty())?;
        }
    }
    let copies = files.iter().map(|name| {
        ensure!(ignored(&repo.root, name)?
            && super::tree_entry(repo, &repo.head, name)?.is_none()
            && super::tree_entry(repo, revision, name)?.is_none(),
            "Choose each ignored project-root file once. Use .env, .env.*, local.properties, *.local or *.txt without links or aliases.");
        read_input(&repo.root, name).map(|(input, _)| input)
    }).collect::<Result<Vec<_>>>()?;
    let script = if commands.is_empty() {
        None
    } else {
        Some(digest(&require_script(repo, revision, &copies, live)?))
    };
    Ok((copies, script))
}

pub(super) fn choices(
    repo: &RepositoryInfo,
    copies: &[CopyInput],
    generates_settings: bool,
) -> Result<Vec<Value>> {
    let mut choices = copies
        .iter()
        .map(|file| {
            json!({
                "path":file.path, "bytes":file.bytes, "selected":true, "sensitive":true
            })
        })
        .collect::<Vec<_>>();
    for name in [
        ".env.local",
        ".env",
        "local.properties",
        "config.local",
        "setup.local",
    ] {
        if (generates_settings && name == OUTPUT)
            || copies.iter().any(|f| f.path.eq_ignore_ascii_case(name))
        {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(repo.root.join(name)) {
            if meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == unsafe { libc::geteuid() }
                && meta.mode() & 0o7133 == 0
                && (1..=MAX_FILE).contains(&meta.len())
                && ignored(&repo.root, name)?
            {
                choices.push(
                    json!({"path":name,"bytes":meta.len(),"selected":false,"sensitive":true}),
                );
            }
        }
    }
    Ok(choices)
}

pub(crate) fn require_settled(db: &Connection) -> Result<()> {
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM workspace_setup_runs WHERE state='preparing')",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "Workspace setup has not confirmed exit. Check the task before continuing."
    );
    Ok(())
}

pub(crate) fn has_private_files(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts a JOIN task_workspace_plans p ON p.task_id=a.task_id
         WHERE a.id=?1 AND p.reserved_base IS NOT NULL AND
            (json_array_length(p.review_json,'$.copies')>0 OR json_array_length(p.review_json,'$.commands')>0))",
        [attempt], |r| r.get(0),
    )?)
}

pub(crate) fn check_command(root: &Path, executable: &Path) -> Result<Command> {
    ensure!(
        cfg!(target_os = "macos") && root.canonicalize()? == root,
        "Cannot verify isolation for this check. Review workspace setup."
    );
    let profile = format!(
        r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-fork process-exec)
(allow sysctl-read)
(allow file-read* (subpath "/usr/lib") (subpath "/System/Library") (subpath "/usr/bin")
    (subpath "/bin") (literal "/dev/null") (subpath {root}))
(allow file-write* (subpath {root}) (literal "/dev/null"))
(deny file-write* (regex #"/[.]git(/|$)"))
"#,
        root = serde_json::to_string(root)?
    );
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", &profile]).arg(executable);
    Ok(command)
}

pub(crate) fn check_report(
    db: &Connection,
    attempt: &str,
    report: &crate::domain::RoleResultReport,
) -> Result<()> {
    if has_private_files(db, attempt)? {
        exclusions(db, attempt)?.check_value(&serde_json::to_value(report)?)?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Inventory {
    root: Value,
    files: Vec<CopyInput>,
}

fn open_private(root: &File, name: &str) -> Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = std::ffi::CString::new(name)?;
    // The open directory and a single component keep creation inside the verified worktree.
    let fd = unsafe {
        libc::openat(
            root.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error())
            .context("Cannot create the private workspace file.");
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn create_private(root: &File, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = open_private(root, name)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn run_script(
    root: &Path,
    directory: &File,
    script: &[u8],
    copies: &[CopyInput],
    uncertain: &mut bool,
) -> Result<CopyInput> {
    let mut profile = format!(
        r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-exec (literal "/bin/sh") (literal "/bin/bash"))
(allow file-read* (subpath "/usr/lib") (subpath "/System/Library") (literal "/bin/sh") (literal "/bin/bash") (literal "/dev/null"))
(allow file-read-metadata (literal {root}))
(allow file-write-data file-read-metadata (literal {output}))
(allow sysctl-read)
"#,
        root = serde_json::to_string(root)?,
        output = serde_json::to_string(&root.join(OUTPUT))?
    );
    for file in copies {
        ensure!(
            read_input(root, &file.path)?.0 == *file,
            "A private setup input changed."
        );
        profile.push_str(&format!(
            "(allow file-read-data file-read-metadata (literal {}))\n",
            serde_json::to_string(&root.join(&file.path))?
        ));
    }
    let output = open_private(directory, OUTPUT)?;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .env_clear()
        .args(["-p", &profile, "/bin/sh", "-eu", "-s"])
        .current_dir(root)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(output.try_clone()?))
        .stderr(Stdio::null());
    // Only async-signal-safe operations are permitted between fork and exec.
    unsafe {
        command.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: MAX_FILE as _,
                rlim_max: MAX_FILE as _,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .context("Cannot start the isolated setup command.")?;
    *uncertain = true;
    let deadline = Instant::now() + Duration::from_secs(5);
    let sent = child
        .stdin
        .take()
        .context("Setup input unavailable.")
        .and_then(|mut pipe| pipe.write_all(script).map_err(Into::into));
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child
                .kill()
                .context("Could not confirm the setup command stopped.")?;
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    *uncertain = false;
    ensure!(
        status.success() && sent.is_ok(),
        "Isolated setup failed. Check the script and available space."
    );
    output.sync_all()?;
    let (settings, _) = read_input(root, OUTPUT)?;
    ensure!(
        settings.matches(&output.metadata()?) && ignored(root, OUTPUT)?,
        "The private settings file changed during setup."
    );
    Ok(settings)
}

pub(super) fn db_workspace_root(db: &Connection) -> Result<PathBuf> {
    let state = db
        .path()
        .map(Path::new)
        .and_then(Path::parent)
        .context("Check the local storage folder.")?;
    Ok(state
        .parent()
        .context("Check the local storage folder.")?
        .join("artifacts/worktrees"))
}

fn reviewed_script(
    repo: &RepositoryInfo,
    base: &str,
    review: &reservation::Review,
) -> Result<Vec<u8>> {
    ensure!(
        review.commands.len() == 1 && review.commands[0] == SETUP,
        "The approved setup command changed."
    );
    let script = require_script(repo, base, &review.copies, true)?;
    ensure!(
        review.inputs.get(SCRIPT_INPUT) == Some(&digest(&script)),
        "The pinned setup script changed. Review workspace setup."
    );
    Ok(script)
}

fn check_workspace(repo: &RepositoryInfo, base: &str, review: &reservation::Review) -> Result<()> {
    let mut private = review
        .copies
        .iter()
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    if !review.commands.is_empty() {
        private.push(OUTPUT.into());
    }
    reservation::require_safe_checkout(repo, &repo.head, &private)?;
    if !private.is_empty() {
        require_ignore_rules(repo, base)?;
    }
    if !review.commands.is_empty() {
        reviewed_script(repo, base, review)?;
    }
    Ok(())
}

pub(crate) fn prepare(store: &Store, attempt: &str) -> Result<()> {
    let (review, id, root, source, base, identity) = {
        let reader = store.independent_reader()?;
        let db = reader.lock()?;
        let binding = reservation::setup_binding(&db, attempt)?;
        let Some(review) = reservation::for_attempt(&db, attempt)? else {
            return Ok(());
        };
        let binding = binding.context("Workspace reservation changed.")?;
        if review.copies.is_empty() && review.commands.is_empty() {
            let mut connection = store.admission_connection()?;
            let tx = connection.transaction()?;
            ensure!(
                reservation::setup_binding(&tx, attempt)?.as_ref() == Some(&binding),
                "Workspace reservation changed."
            );
            crate::delivery::bind_workspace(&tx, attempt)?;
            return Ok(tx.commit()?);
        }
        if db.query_row("SELECT EXISTS(SELECT 1 FROM workspace_setup_runs s JOIN workspaces w ON w.id=s.workspace_id
             WHERE w.attempt_id=?1)", [attempt], |r| r.get::<_, bool>(0))? {
            return reviewed_exclusions(&db, attempt, &review).map(|_| ());
        }
        let workspace =
            |db: &Connection| -> Result<(String, String, String, String, String, String)> {
                db.query_row(
            "SELECT w.id,w.path,p.repository_path,w.base_revision,w.repository_identity,w.worktree_head
             FROM workspaces w JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
             JOIN projects p ON p.id=t.project_id
             WHERE a.id=?1 AND w.state IN ('reserved','unknown','recovery_required')
             AND CASE WHEN EXISTS(SELECT 1 FROM rework_intents WHERE new_attempt_id=a.id)
                 THEN EXISTS(SELECT 1 FROM rework_workspace_bindings b
                             WHERE b.workspace_id=w.id AND b.intent_state='materializing')
                 ELSE w.worktree_head=w.base_revision END
             AND w.path!=p.repository_path AND coalesce(json_extract(w.policy_json,'$.workspace_mode'),'isolated_worktree')='isolated_worktree'
             AND NOT EXISTS(SELECT 1 FROM chat_project_leases WHERE project_id=p.id)
             AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
             AND NOT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id WHERE g.attempt_id=a.id)
             AND EXISTS(SELECT 1 FROM claims c WHERE c.task_id=t.id AND c.repository_identity=w.repository_identity
                AND c.attempt_id IN (a.id,a.parent_attempt_id) AND c.state IN ('reserved','unknown','running'))",
            [attempt], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
        ).context("This workspace is no longer available for setup.")
            };
        let observed = workspace(&db)?;
        let (id, path, project, base, identity, head) = observed.clone();
        ensure!(
            crate::workflow::task_access::dispatch_allowed_in(
                &db,
                &store.compatibility_bundles,
                attempt
            )?,
            "Task access changed. Check this task before preparing files."
        );
        let root = PathBuf::from(path);
        let source = PathBuf::from(project);
        super::require_isolated_worktree(&source, &root)?;
        let repo = inspect_for_registration(&root)?;
        super::branch::verify_preparation(&db, attempt)?;
        ensure!(
            repo.root == root
                && repo.identity == identity
                && (repo.branch.is_none() || super::branch::managed(&db, attempt)?)
                && root == db_workspace_root(&db)?.canonicalize()?.join(attempt)
                && repo.head == head
                && super::is_ancestor(&repo, &base, &head)?
                && root.file_name().is_some_and(|name| name == attempt),
            "The isolated workspace changed. Review the task."
        );
        check_workspace(&repo, &base, &review)?;
        let inventory = json!({"root":super::checkout_identity(&repo)?,
            "copies":review.copies,"commands":review.commands,
            "output":(!review.commands.is_empty()).then_some(OUTPUT)});
        let mut connection = store.admission_connection()?;
        let tx = connection.transaction()?;
        ensure!(
            workspace(&tx)? == observed
                && reservation::setup_binding(&tx, attempt)?.as_ref() == Some(&binding)
                && crate::workflow::task_access::dispatch_allowed_in(
                    &tx,
                    &store.compatibility_bundles,
                    attempt
                )?,
            "Workspace setup authorization changed."
        );
        crate::delivery::bind_workspace(&tx, attempt)?;
        tx.execute(
            "INSERT INTO workspace_setup_runs(workspace_id,state,inventory_json)
            VALUES(?1,'preparing',?2)",
            params![id, inventory.to_string()],
        )?;
        tx.commit()?;
        (review, id, root, source, base, inventory["root"].clone())
    };

    let mut command_uncertain = false;
    let prepared = (|| -> Result<Inventory> {
        super::require_isolated_worktree(&source, &root)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&root)?;
        let meta = directory.metadata()?;
        ensure!(
            identity["root"]["device"] == meta.dev() && identity["root"]["inode"] == meta.ino(),
            "The isolated workspace was replaced."
        );
        let mut files = Vec::new();
        ensure!(
            crate::database::available_capacity(&root)? >= 1024 * 1024,
            "Free space for workspace setup."
        );
        for input in &review.copies {
            let (observed, bytes) = read_input(&source, &input.path)?;
            ensure!(
                observed == *input
                    && ignored(&source, &input.path)?
                    && ignored(&root, &input.path)?,
                "A selected file or its ignore rule changed. Review workspace setup."
            );
            create_private(&directory, &input.path, &bytes)?;
            let (copy, _) = read_input(&root, &input.path)?;
            ensure!(
                copy.digest == input.digest,
                "Could not verify a private workspace copy."
            );
            files.push(copy);
        }
        if !review.commands.is_empty() {
            let repo = inspect_for_registration(&root)?;
            ensure!(
                super::checkout_identity(&repo)? == identity,
                "The approved workspace changed."
            );
            let script = reviewed_script(&repo, &base, &review)?;
            {
                let reader = store.independent_reader()?;
                let db = reader.lock()?;
                ensure!(
                    reservation::for_attempt(&db, attempt)?.as_ref() == Some(&review)
                        && crate::workflow::task_access::dispatch_allowed_in(
                            &db,
                            &store.compatibility_bundles,
                            attempt
                        )?,
                    "Task access or workspace setup changed before the command could start."
                );
            }
            super::require_isolated_worktree(&source, &root)?;
            let output = run_script(&root, &directory, &script, &files, &mut command_uncertain)?;
            files.push(output);
        }
        Ok(Inventory {
            root: identity,
            files,
        })
    })();
    let db = store.lock()?;
    match prepared {
        Ok(inventory) => {
            ensure!(
                db.execute(
                    "UPDATE workspace_setup_runs SET state='ready',inventory_json=?2
                WHERE workspace_id=?1 AND state='preparing'",
                    params![id, serde_json::to_string(&inventory)?]
                )? == 1,
                "Check the workspace setup outcome before continuing."
            );
            drop(db);
            let reader = store.independent_reader()?;
            let verified = reader.lock()?;
            require_ready(&verified, attempt)
        }
        Err(error) => {
            if !command_uncertain {
                db.execute("UPDATE workspace_setup_runs SET state='failed' WHERE workspace_id=?1 AND state='preparing'", [id])?;
            }
            Err(error)
        }
    }
}

#[derive(Default)]
pub(crate) struct Exclusions {
    pub paths: BTreeSet<String>,
    contents: Vec<String>,
    script: Option<String>,
}

impl Exclusions {
    fn add_private(&mut self, bytes: Vec<u8>) -> Result<()> {
        let text = String::from_utf8(bytes)?;
        for line in text.lines() {
            let value = line
                .split_once('=')
                .map_or(line, |(_, value)| value)
                .trim()
                .trim_matches(['"', '\'']);
            if !value.is_empty() {
                self.contents.push(value.to_owned());
            }
        }
        if !text.is_empty() {
            self.contents.push(text);
        }
        self.contents.sort_unstable_by_key(String::len);
        Ok(())
    }

    pub(super) fn for_edits(repo: &RepositoryInfo, copies: &[CopyInput]) -> Result<Self> {
        let mut result = Self::default();
        for file in copies {
            let (actual, bytes) = read_input(&repo.root, &file.path)?;
            ensure!(actual == *file, "Private setup changed. Review again.");
            result.paths.insert(file.path.clone());
            result.add_private(bytes)?;
        }
        Ok(result)
    }

    pub(crate) fn check_file(&self, path: &str, bytes: &[u8]) -> Result<()> {
        // Literal defaults can also appear in the approved script itself.
        if path == "setup.sh"
            && self
                .script
                .as_ref()
                .is_some_and(|hash| *hash == digest(bytes))
        {
            return Ok(());
        }
        self.check(bytes)
    }

    pub(crate) fn check_value(&self, value: &Value) -> Result<()> {
        match value {
            Value::String(text) => self.check(text.as_bytes())?,
            Value::Array(items) => {
                for item in items {
                    self.check_value(item)?;
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    self.check(key.as_bytes())?;
                    self.check_value(item)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn check(&self, bytes: &[u8]) -> Result<()> {
        let Some(shortest) = self.contents.first() else {
            return Ok(());
        };
        // A UTF-8 setup value cannot straddle an invalid byte. Scan every
        // valid run without replacing invalid bytes or stopping at NUL.
        if bytes.utf8_chunks().any(|chunk| {
            let text = chunk.valid();
            text.len() >= shortest.len()
                && self
                    .contents
                    .iter()
                    .take_while(|secret| secret.len() <= text.len())
                    .any(|secret| text.contains(secret.as_str()))
        }) {
            bail!("A result contains private workspace setup data. Remove that data before continuing.");
        }
        Ok(())
    }
}

pub(crate) fn exclusions(db: &Connection, attempt: &str) -> Result<Exclusions> {
    let Some(review) = reservation::for_attempt(db, attempt)? else {
        return Ok(Exclusions::default());
    };
    reviewed_exclusions(db, attempt, &review)
}

fn reviewed_exclusions(
    db: &Connection,
    attempt: &str,
    review: &reservation::Review,
) -> Result<Exclusions> {
    let mut result = Exclusions::default();
    let (path, base, source): (String, String, String) = db.query_row(
        "SELECT w.path,w.base_revision,p.repository_path FROM workspaces w
         JOIN attempts a ON a.id=w.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN projects p ON p.id=t.project_id WHERE w.attempt_id=?1",
        [attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    super::require_probe_storage(Path::new(&source))?;
    let root = Path::new(&path);
    let repo = inspect_for_registration(root)?;
    check_workspace(&repo, &base, review)?;
    if review.copies.is_empty() && review.commands.is_empty() {
        return Ok(result);
    }
    let raw: String = db.query_row(
        "SELECT s.inventory_json FROM workspace_setup_runs s JOIN workspaces w ON w.id=s.workspace_id
         WHERE w.attempt_id=?1 AND s.state='ready'", [attempt], |r| r.get(0),
    ).optional()?.context("Workspace setup has not confirmed completion. Check the task.")?;
    let inventory: Inventory = serde_json::from_str(&raw)?;
    ensure!(
        repo.root == root
            && inventory.root == super::checkout_identity(&repo)?
            && inventory.files.len() == review.copies.len() + review.commands.len(),
        "This workspace no longer matches its setup record."
    );
    for (index, file) in inventory.files.iter().enumerate() {
        let (actual, bytes) = read_input(root, &file.path)?;
        ensure!(
            actual == *file && ignored(root, &file.path)? && result.paths.insert(file.path.clone()),
            "A private workspace file was changed, moved or staged. Restore it before continuing."
        );
        if let Some(input) = review.copies.get(index) {
            ensure!(
                file.path == input.path && file.digest == input.digest,
                "The workspace copy changed."
            );
        } else {
            ensure!(
                file.path == OUTPUT && review.commands.len() == 1 && review.commands[0] == SETUP,
                "The private setup output changed."
            );
            result.script = review.inputs.get(SCRIPT_INPUT).cloned();
        }
        result.add_private(bytes)?;
    }
    result
        .contents
        .sort_unstable_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
    result.contents.dedup();
    Ok(result)
}

pub(crate) fn require_ready(db: &Connection, attempt: &str) -> Result<()> {
    exclusions(db, attempt).map(|_| ())
}

pub(crate) fn ready_binding(store: &Store, attempt: &str) -> Result<Option<String>> {
    let reader = store.independent_reader()?;
    let db = reader.lock()?;
    let binding = reservation::setup_binding(&db, attempt)?;
    require_ready(&db, attempt)?;
    Ok(binding)
}

pub(crate) fn require_pinned_ready(db: &Connection, attempt: &str) -> Result<()> {
    let review =
        reservation::for_attempt(db, attempt)?.context("Missing task workspace review.")?;
    reviewed_exclusions(db, attempt, &review).map(|_| ())
}

// Copy the verified workspace inventory, including generated settings. Delivery
// never runs setup again or collects new files from the user's checkout.
pub(crate) fn delivery_inputs(
    db: &Connection,
    attempt: &str,
    private: &RepositoryInfo,
    create: bool,
) -> Result<(Exclusions, String)> {
    let review = reservation::for_attempt(db, attempt)?
        .context("Delivery needs the original workspace review.")?;
    let excluded = reviewed_exclusions(db, attempt, &review)?;
    let mut copies = Vec::new();
    if !excluded.paths.is_empty() {
        let (path, raw): (String, String) = db
            .query_row(
                "SELECT w.path,s.inventory_json FROM workspaces w
             JOIN workspace_setup_runs s ON s.workspace_id=w.id AND s.state='ready'
             JOIN attempts a ON a.id=w.attempt_id JOIN task_workspace_plans p ON p.task_id=a.task_id
             WHERE a.id=?1 AND p.explicit_review=1 AND p.reserved_base=w.base_revision",
                [attempt],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .context("Review private file access before preparing delivery.")?;
        ensure!(
            review.delivery_copy,
            "Private delivery access was not reviewed."
        );
        require_ignore_rules(private, &private.head)?;
        if !review.commands.is_empty() {
            reviewed_script(private, &private.head, &review)?;
        }
        let inventory: Inventory = serde_json::from_str(&raw)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&private.root)?;
        for item in inventory.files {
            let (source, bytes) = read_input(Path::new(&path), &item.path)?;
            ensure!(
                source == item
                    && excluded.paths.contains(&item.path)
                    && ignored(&private.root, &item.path)?
                    && super::tree_entry(private, &private.head, &item.path)?.is_none(),
                "A private setup file changed or is tracked in the candidate."
            );
            if create {
                create_private(&directory, &item.path, &bytes)?;
            }
            let (copy, data) = read_input(&private.root, &item.path)?;
            ensure!(
                data == bytes && copy.mode & 0o777 == 0o600,
                "The private delivery copy changed."
            );
            copies.push(copy);
        }
    }
    Ok((excluded, crate::store::json_hash(&(review, copies))?))
}

#[cfg(target_os = "macos")]
#[test]
fn setup_sandbox_only_reads_selected_copies() -> Result<()> {
    let root =
        std::env::temp_dir().join(format!("agentpane-setup-access-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root)?;
    let root = root.canonicalize()?;
    let directory = File::open(&root)?;
    create_private(&directory, "chosen.local", b"selected\n")?;
    create_private(&directory, "other.local", b"unselected\n")?;
    let copies = [read_input(&root, "chosen.local")?.0];
    let script = b"#!/bin/sh\nIFS= read -r VALUE < chosen.local\nprintf '%s\\n' \"first=$VALUE\"\nIFS= read -r VALUE < other.local\nprintf '%s\\n' \"second=$VALUE\"\n";
    assert!(!supported_script(script, &copies));
    // Exercise the OS boundary independently of script approval.
    let mut uncertain = false;
    let result = run_script(&root, &directory, script, &copies, &mut uncertain);
    assert!(!uncertain);
    assert!(matches!(result, Err(error) if error.to_string().contains("Isolated setup failed")));
    assert_eq!(fs::read(root.join(OUTPUT))?, b"first=selected\n");
    fs::remove_dir_all(root)?;
    Ok(())
}
