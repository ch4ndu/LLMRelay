use super::{git::Git, ReviewFile};
use anyhow::{bail, ensure, Context, Result};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) fn close_inherited_descriptors(cmd: &mut Command) -> Result<()> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    ensure!(
        unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0
            && (3..=1_048_576).contains(&limit.rlim_cur),
        "Cannot verify inherited descriptors."
    );
    let end = limit.rlim_cur as i32;
    // Preserve Rust's exec-error pipe until exec. Only async-signal-safe syscalls here.
    unsafe {
        cmd.pre_exec(move || {
            for fd in 3..end {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            Ok(())
        });
    }
    Ok(())
}

pub(super) fn isolate_descriptors(cmd: &mut Command, bytes: u64) -> Result<()> {
    close_inherited_descriptors(cmd)?;
    unsafe {
        cmd.pre_exec(move || {
            let cap = libc::rlimit {
                rlim_cur: bytes as _,
                rlim_max: bytes as _,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &cap) != 0 || libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

pub(super) fn profile(root: &Path, hook: Option<(&Path, &[ReviewFile], &str)>) -> Result<String> {
    ensure!(
        cfg!(target_os = "macos")
            && root.canonicalize()? == root
            && Path::new("/usr/bin/sandbox-exec").is_file(),
        "Private checks and hooks require the verified Mac sandbox."
    );
    let mut policy = format!(
        r#"(version 1)
(deny default)
(import "dyld-support.sb")
(allow process-fork sysctl-read)
(allow process-exec (literal "/bin/sh") (literal "/bin/bash"))
(allow file-read* (literal "/dev/null") (literal "/dev/urandom") (literal "/bin/sh") (literal "/bin/bash")
    (subpath "/usr/lib") (subpath "/System/Library") (subpath {root}))
(allow file-write-data (literal "/dev/null"))
"#,
        root = serde_json::to_string(root)?
    );
    if let Some((git, files, name)) = hook {
        let file = serde_json::to_string(&root.join(".git/hooks").join(name))?;
        if matches!(name, "prepare-commit-msg" | "commit-msg") {
            let message = serde_json::to_string(&root.join(".git/COMMIT_EDITMSG"))?;
            policy.push_str(&format!("(allow file-write-data (literal {message}))\n"));
        }
        let client = serde_json::to_string(git)?;
        let prefix = git
            .parent()
            .and_then(Path::parent)
            .context("Unsupported Git installation.")?;
        let libraries = serde_json::to_string(&prefix.join("lib"))?;
        policy.push_str(&format!(
            "(allow process-exec (literal {client}) (literal {file}))\n\
             (allow file-read* (literal {client}) (subpath {libraries}))\n"
        ));
        for ancestor in root.ancestors().chain(git.ancestors()) {
            let path = serde_json::to_string(ancestor)?;
            policy.push_str(&format!("(allow file-read-metadata (literal {path}))\n"));
        }
        for change in files.iter().filter(|f| f.after.is_some()) {
            let path = serde_json::to_string(&root.join(&change.path))?;
            policy.push_str(&format!("(allow file-write-data (literal {path}))\n"));
        }
    }
    ensure!(
        policy.len() <= 48 * 1024,
        "The reviewed hook has too many write targets."
    );
    Ok(policy)
}

#[cfg(test)]
pub(super) fn check(git: &Git, root: &Path, script: &str) -> Result<Command> {
    let mut cmd = git.private(root, Path::new("/usr/bin/sandbox-exec"));
    cmd.args(["-p", &profile(root, None)?, "/bin/sh", script]);
    Ok(cmd)
}

pub(super) fn hook(git: &Git, root: &Path, files: &[ReviewFile], name: &str) -> Result<Command> {
    ensure!(git.hooks.contains_key(name), "The selected hook changed.");
    let (mut cmd, client) = git.hook_command(root)?;
    cmd.arg("-p")
        .arg(profile(root, Some((client, files, name)))?)
        .arg(client)
        .args(["hook", "run", name]);
    if matches!(name, "prepare-commit-msg" | "commit-msg") {
        cmd.args(["--", ".git/COMMIT_EDITMSG"]);
        if name == "prepare-commit-msg" {
            cmd.arg("message");
        }
    }
    Ok(cmd)
}

pub(super) fn session_stopped(session: i32) -> Result<bool> {
    Ok(session > 0 && empty_session(session)? && empty_session(session)?)
}

fn empty_session(session: i32) -> Result<bool> {
    for process in crate::supervisor::process_inventory()? {
        if process.pgid == session {
            return Ok(false);
        }
        let id = unsafe { libc::getsid(process.pid as _) };
        if id == session {
            return Ok(false);
        }
        if id < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            bail!("Cannot confirm that delivery children stopped.");
        }
    }
    Ok(true)
}

pub(super) fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    // An unreaped leader still owns this numeric session and group.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(2);
    while child.try_wait()?.is_none() {
        ensure!(
            Instant::now() < deadline,
            "Cannot confirm private process exit."
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

// Err leaves the durable phase in doubt. Only confirmed exit can settle it.
#[cfg(test)]
pub(super) fn run(
    command: Command,
    timeout: Duration,
    cancelled: &AtomicBool,
    started: impl FnOnce(i32) -> Result<()>,
) -> Result<bool> {
    run_while(
        command,
        timeout,
        || !cancelled.load(Ordering::Acquire),
        started,
    )
}

pub(super) fn run_while(
    command: Command,
    timeout: Duration,
    allowed: impl Fn() -> bool,
    started: impl FnOnce(i32) -> Result<()>,
) -> Result<bool> {
    run_input(command, Stdio::null(), timeout, allowed, started)
}

pub(super) fn run_input(
    mut command: Command,
    input: Stdio,
    timeout: Duration,
    allowed: impl Fn() -> bool,
    started: impl FnOnce(i32) -> Result<()>,
) -> Result<bool> {
    command
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    isolate_descriptors(&mut command, 512 * 1024)?;
    if !allowed() {
        return Ok(false);
    }
    let mut child = command
        .spawn()
        .context("Cannot start the private delivery command.")?;
    let session = child.id() as i32;
    let recorded = started(session);
    let deadline = Instant::now() + timeout;
    let success = loop {
        if let Some(status) = child.try_wait()? {
            break status.success();
        }
        if recorded.is_err() || !allowed() || Instant::now() >= deadline {
            stop(&mut child)?;
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    recorded?;
    ensure!(
        session_stopped(session)?,
        "Private delivery may still have active children. Recovery is required."
    );
    Ok(success && allowed())
}
