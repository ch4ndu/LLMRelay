use super::native::Capability;
use super::protection::{verified_version, Launch};
use crate::operations::Application;
use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) fn size(rows: u16, columns: u16) -> Result<libc::winsize> {
    ensure!(
        (2..=512).contains(&rows) && (2..=1024).contains(&columns),
        "Invalid terminal dimensions."
    );
    Ok(libc::winsize {
        ws_row: rows,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    })
}

pub(super) fn resize(file: &File, rows: u16, columns: u16) -> Result<()> {
    let size = size(rows, columns)?;
    // The caller holds the live terminal lock for this descriptor.
    ensure!(
        unsafe { libc::ioctl(file.as_raw_fd(), libc::TIOCSWINSZ as _, &size) } == 0,
        "Terminal resize failed."
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn descriptor_bound() -> Result<i32> {
    let mut maximum = 0_i32;
    let mut length = std::mem::size_of_val(&maximum);
    // The per-process soft limit can have been lowered after a descriptor was opened.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.maxfilesperproc".as_ptr(),
            std::ptr::addr_of_mut!(maximum).cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    ensure!(
        result == 0
            && length == std::mem::size_of_val(&maximum)
            && (3..=1_048_576).contains(&maximum),
        "Cannot establish the complete descriptor range."
    );
    Ok(maximum)
}

#[cfg(not(target_os = "macos"))]
fn descriptor_bound() -> Result<i32> {
    anyhow::bail!("Protected Chat is available only on macOS.")
}

pub(super) fn sandbox(plan: &Launch, pty: bool) -> Result<Command> {
    let limit = descriptor_bound()?;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command
        .arg("-p")
        .arg(&plan.policy)
        .arg(&plan.image.canonical_path)
        .current_dir(&plan.folder)
        .env_clear()
        .env("PWD", &plan.folder);
    if let Some(native) = &plan.native {
        command.envs(native.environment());
    } else {
        command
            .env("HOME", &plan.home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_UPDATES", "1")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CMUX_CODEX_HOOKS_DISABLED", "1");
        for key in ["USER", "LOGNAME", "SHELL", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    // Mark every descriptor beyond stdio, including descriptors opened without CLOEXEC
    // by a library. Keep Rust's exec error pipe available until a successful exec.
    unsafe {
        command.pre_exec(move || {
            if pty
                && (libc::setsid() < 0
                    || libc::ioctl(1, libc::TIOCSCTTY as _, 0) < 0
                    || libc::tcsetpgrp(1, libc::getpgrp()) < 0)
            {
                return Err(std::io::Error::last_os_error());
            }
            for fd in 3..limit {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            Ok(())
        });
    }
    Ok(command)
}

fn require_opening(app: &Application, id: &str, plan: &Launch) -> Result<()> {
    let db = app.store.lock()?;
    ensure!(
        app.dispatch_enabled()
            && !app.is_draining()
            && !crate::workflow::start::restore_held(&db)?
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM chats WHERE id=?1 AND state='opening')",
                [id],
                |r| r.get::<_, bool>(0)
            )?,
        "The chat was closed before launch."
    );
    plan.check_lease(&db, id)
}

pub(super) fn matches_version(digest: Option<&str>, output: &[u8]) -> bool {
    digest
        .and_then(verified_version)
        .is_some_and(|version| output.strip_suffix(b"\n").unwrap_or(output) == version.as_bytes())
}

pub(super) fn spawn(app: &Application, plan: &Launch, id: &str) -> Result<(Child, File)> {
    plan.revalidate(app)?;
    if let Some(native) = &plan.native {
        native.admit(app, plan)?;
    }
    require_opening(app, id, plan)?;
    let shell = plan
        .native
        .as_ref()
        .is_some_and(|native| native.binding.mode == Capability::Shell);
    if !shell {
        let (status, output) = crate::providers::bounded_inspection(
            sandbox(plan, false)?.arg("--version"),
            "inspect protected Claude",
            Duration::from_secs(10),
        )?;
        ensure!(
            status.success() && matches_version(plan.image.sha256.as_deref(), &output),
            "Installed Claude version changed."
        );
    }
    let mut command = sandbox(plan, true)?;
    if let Some(native) = &plan.native {
        command.args(native.arguments()?);
    } else {
        command.args([
            "--model",
            &plan.profile.model,
            "--effort",
            &plan.profile.effort,
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--setting-sources",
            "",
            "--disable-slash-commands",
            "--permission-mode",
            "dontAsk",
            "--tools",
            "",
            "--no-session-persistence",
            "--session-id",
            &plan.session_id.to_string(),
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "-p",
        ]);
    }
    let mut primary = -1;
    let mut secondary = -1;
    let mut initial = size(34, 112)?;
    // openpty returns two independently owned descriptors. Transfer both to File immediately.
    let result = unsafe {
        libc::openpty(
            &mut primary,
            &mut secondary,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut initial,
        )
    };
    ensure!(result == 0, "Cannot reserve a terminal.");
    let master = unsafe { File::from_raw_fd(primary) };
    let slave = unsafe { File::from_raw_fd(secondary) };
    for fd in [primary, secondary] {
        ensure!(
            fd > 2 && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
            "Cannot isolate terminal descriptors."
        );
    }
    nonblocking(&master)?;
    if plan.native.is_some() {
        command
            .stdin(slave.try_clone()?)
            .stderr(slave.try_clone()?)
            .stdout(slave);
    } else {
        // Stream JSON must cross the output PTY without line-discipline translation.
        let mut attrs = std::mem::MaybeUninit::<libc::termios>::uninit();
        ensure!(
            unsafe { libc::tcgetattr(secondary, attrs.as_mut_ptr()) } == 0,
            "Cannot read terminal settings."
        );
        let mut attrs = unsafe { attrs.assume_init() };
        unsafe { libc::cfmakeraw(&mut attrs) };
        ensure!(
            unsafe { libc::tcsetattr(secondary, libc::TCSANOW, &attrs) } == 0,
            "Cannot disable terminal echo."
        );
        command
            .stdin(Stdio::piped())
            .stdout(slave)
            .stderr(Stdio::null());
    }
    plan.revalidate(app)?;
    let _admission = app
        .intake_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat admission unavailable"))?;
    require_opening(app, id, plan)?;
    let child = command.spawn().context("Protected Claude launch failed")?;
    Ok((child, master))
}

pub(super) fn nonblocking(file: &impl AsRawFd) -> Result<()> {
    let fd = file.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
        "Cannot configure the chat stream."
    );
    Ok(())
}

// No service locks while waiting for pipe space. Each piece fits the POSIX
// minimum atomic pipe write. A short or uncertain write retires the stream.
pub(super) fn write_body(pipe: &impl AsRawFd, bytes: &[u8]) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(2);
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    let mut wait_writable = || -> Result<()> {
        let left = until.saturating_duration_since(Instant::now()).as_millis() as i32;
        ensure!(
            left > 0 && unsafe { libc::poll(&mut fd, 1, left) } == 1 && fd.revents == libc::POLLOUT,
            "Chat input is unavailable."
        );
        Ok(())
    };
    for part in bytes.chunks(512) {
        wait_writable()?;
        write_once(pipe, part)?;
    }
    // Reserve room for the delimiter before taking the final ownership locks.
    wait_writable()
}

pub(super) fn write_once(pipe: &impl AsRawFd, bytes: &[u8]) -> Result<()> {
    // The borrowed pipe stays open and nonblocking for this single write.
    let written = unsafe { libc::write(pipe.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
    ensure!(
        written == bytes.len() as isize,
        "Could not confirm delivery. Nothing will be resent."
    );
    Ok(())
}
