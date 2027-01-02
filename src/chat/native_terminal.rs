use super::{
    native::Capability,
    protocol::{Action, Terminal},
    terminal::{release_others, Live},
};
use crate::{
    domain::PeerProcessIdentity,
    operations::Application,
    supervisor::{paired_generation_start, ProcessInfo},
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::params;
use std::{
    os::fd::AsRawFd,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_INPUT: usize = 16 * 1024;
const PART: usize = 512;
const WITHHELD: &str =
    "The program in front changed. No input was sent. Review the terminal and take the keyboard again.";
const PARTIAL: &str =
    "Only part of this input may have arrived. Nothing will be resent. Check the terminal before typing.";

// One exact process generation in the terminal's foreground group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Job {
    group: i32,
    pid: u32,
    birth: String,
}

impl Job {
    pub(super) fn current(&self, live: &Live) -> bool {
        let pid = self.pid as i32;
        live.foreground_group() == self.group
            && unsafe { libc::getpgid(pid) } == self.group
            && unsafe { libc::getsid(pid) } == live.anchor.pid as i32
            && paired_generation_start(self.pid).is_ok_and(|birth| birth == self.birth)
    }

    fn leader(live: &Live) -> Option<Self> {
        let job = Self {
            group: live.anchor.process_group_id,
            pid: live.anchor.pid,
            birth: live.birth.clone(),
        };
        job.current(live).then_some(job)
    }
}

// The observed members of the foreground group in one process inventory.
pub(super) struct Foreground {
    captured: SystemTime,
    group: i32,
    pids: Vec<u32>,
}

impl Foreground {
    pub(super) fn new<'a>(
        group: i32,
        captured: SystemTime,
        members: impl Iterator<Item = &'a ProcessInfo>,
    ) -> Self {
        let mut pids = members
            .filter(|row| row.pgid == group)
            .map(|row| row.pid)
            .collect::<Vec<_>>();
        pids.sort_unstable_by_key(|pid| (*pid as i32 != group, *pid));
        Self {
            captured,
            group,
            pids,
        }
    }

    pub(super) fn job(&self, live: &Live) -> Option<Job> {
        let leader_only = live
            .plan
            .native
            .as_ref()
            .is_none_or(|native| native.binding.mode == Capability::Claude);
        self.pids
            .iter()
            .copied()
            .filter(|pid| !leader_only || *pid == live.anchor.pid)
            .find_map(|pid| {
                let job = Job {
                    group: self.group,
                    pid,
                    birth: paired_generation_start(pid).ok()?,
                };
                // A process older than the inventory cannot be a later reuse of its PID.
                (started_before(&job.birth, self.captured) && job.current(live)).then_some(job)
            })
    }
}

fn started_before(birth: &str, captured: SystemTime) -> bool {
    let Some((seconds, micros)) = birth.split_once(':') else {
        return false;
    };
    let (Ok(seconds), Ok(micros)) = (seconds.parse::<u64>(), micros.parse::<u64>()) else {
        return false;
    };
    captured
        .duration_since(UNIX_EPOCH)
        .is_ok_and(|at| Duration::from_secs(seconds) + Duration::from_micros(micros) < at)
}

#[derive(Default)]
pub(super) struct Keyboard {
    pub ended: bool,
    pub writing: bool,
    job: Option<Job>,
    revision: i64,
}

impl Keyboard {
    pub(super) fn revision(&self) -> i64 {
        self.revision
    }

    pub(super) fn ready(&self) -> bool {
        self.job.is_some() && !self.ended
    }

    fn verified(&self, live: &Live) -> bool {
        !self.ended && self.job.as_ref().is_some_and(|job| job.current(live))
    }

    // Returns whether the job changed, which retires the current input owner.
    fn replace(&mut self, job: Option<Job>) -> bool {
        if self.job == job {
            return false;
        }
        self.job = job;
        self.revision += 1;
        self.writing = false;
        true
    }

    pub(super) fn observe(&mut self, live: &Live, foreground: &Foreground) -> bool {
        !self.verified(live) && self.replace(foreground.job(live))
    }

    pub(super) fn check(&mut self, live: &Live) -> bool {
        !self.verified(live) && self.replace(Job::leader(live))
    }
}

fn decode(data: Option<&str>) -> Result<Vec<u8>> {
    let data = data.context("Missing input.")?;
    let bytes = STANDARD.decode(data).context("Invalid input encoding.")?;
    ensure!(
        (1..=MAX_INPUT).contains(&bytes.len()) && STANDARD.encode(&bytes) == data,
        "Send between 1 byte and 16 KiB at a time."
    );
    Ok(bytes)
}

// Each part repeats every ownership check under the locks that order it
// against Close. No lock is held while the terminal is full.
fn write_input(
    app: &Application,
    live: &Live,
    peer: &PeerProcessIdentity,
    request: &Terminal,
) -> Result<()> {
    let bytes = decode(request.data.as_deref())?;
    let until = Instant::now() + Duration::from_secs(2);
    let mut sent = 0;
    let mut begun = false;
    let delivery = (|| -> Result<()> {
        loop {
            {
                let (mut screen, db) = live.input_guards(&app.store)?;
                let revision = live.open_revision(app, &db, request)?;
                if !begun {
                    screen.advance(peer, request, revision)?;
                    begun = true;
                }
                ensure!(
                    screen.fresh()
                        && screen.owns(peer, request, revision)
                        && live.current_process().is_ok(),
                    WITHHELD
                );
                let keyboard = screen.keyboard.as_mut().context(WITHHELD)?;
                ensure!(keyboard.verified(live), WITHHELD);
                keyboard.writing = true;
                let part = &bytes[sent..bytes.len().min(sent + PART)];
                // The live terminal owns this nonblocking descriptor.
                let written = unsafe {
                    libc::write(live.master.as_raw_fd(), part.as_ptr().cast(), part.len())
                };
                if written > 0 {
                    sent += written as usize;
                } else if written < 0 {
                    let kind = std::io::Error::last_os_error().kind();
                    ensure!(
                        matches!(
                            kind,
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ),
                        "The terminal is no longer accepting input."
                    );
                }
                if sent == bytes.len() {
                    keyboard.writing = false;
                    return Ok(());
                }
            }
            ensure!(
                Instant::now() < until,
                "The terminal is not accepting input."
            );
            let mut writable = libc::pollfd {
                fd: live.master.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            unsafe { libc::poll(&mut writable, 1, 20) };
        }
    })();
    let Err(error) = delivery else {
        return Ok(());
    };
    let mut screen = live
        .terminal
        .lock()
        .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?;
    // Another attachment may already own this terminal. Retire only our own.
    screen.release(peer, &request.binding);
    screen.check_job(live);
    drop(screen);
    if sent > 0 {
        anyhow::bail!(PARTIAL);
    }
    Err(error)
}

fn attach(
    app: &Application,
    live: &Live,
    peer: &PeerProcessIdentity,
    request: &Terminal,
) -> Result<()> {
    let _intake = app
        .intake_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Chat admission unavailable."))?;
    let (mut screen, db) = live.input_guards(&app.store)?;
    screen.check_job(live);
    ensure!(
        screen
            .keyboard
            .as_ref()
            .is_some_and(|keyboard| keyboard.verified(live)),
        WITHHELD
    );
    let revision = live.open_revision(app, &db, request)?;
    screen.attach(peer, request, revision)?;
    let published = db.execute(
        "UPDATE chats SET attachment_revision=attachment_revision+1
         WHERE id=?1 AND epoch=?2 AND state='open' AND attachment_revision=?3",
        params![request.chat_id, request.epoch, revision],
    );
    if !matches!(published, Ok(1)) {
        screen.invalidate();
        anyhow::bail!("Attachment changed. Refresh and explicitly attach again.");
    }
    drop(db);
    drop(screen);
    release_others(app, peer, &request.chat_id)
}

pub(super) fn send(
    app: &Application,
    live: &Live,
    peer: &PeerProcessIdentity,
    request: &Terminal,
) -> Result<&'static str> {
    let identity = match request.kind {
        Action::Message | Action::Detach => Ok(()),
        Action::Attach => live
            .plan
            .revalidate(app)
            .and_then(|()| live.current_process()),
        Action::Input | Action::Resize => live
            .plan
            .check_input(app)
            .and_then(|()| live.current_process()),
    };
    if let Err(error) = identity {
        live.terminal
            .lock()
            .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?
            .invalidate();
        return Err(error);
    }
    match request.kind {
        Action::Message => anyhow::bail!("This terminal accepts only keyboard input."),
        Action::Input => {
            write_input(app, live, peer, request)?;
            Ok("input")
        }
        Action::Attach => {
            attach(app, live, peer, request)?;
            Ok("attach")
        }
        Action::Resize => {
            let (screen, db) = live.input_guards(&app.store)?;
            let revision = live.open_revision(app, &db, request)?;
            live.resize(app, screen, db, peer, request, revision)?;
            Ok("resize")
        }
        Action::Detach => {
            live.terminal
                .lock()
                .map_err(|_| anyhow::anyhow!("Terminal unavailable."))?
                .release(peer, &request.binding);
            Ok("detach")
        }
    }
}
