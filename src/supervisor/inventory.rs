use super::{set_nonblocking, ProcessInfo, ProcessInventoryUnavailable};
use crate::diagnostics::baseline::{Outcome, Stage};
use crate::domain::{same_process_start, ProcessGenerationAnchor};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::Read;
use std::process::Command;
use std::time::{Duration as StdDuration, Instant};

pub(crate) fn process_inventory() -> Result<Vec<ProcessInfo>> {
    inventory_for(Stage::OtherInventory)
}

pub(super) fn inventory_for(purpose: Stage) -> Result<Vec<ProcessInfo>> {
    inventory_for_until(purpose, || false)?.context("Process inspection was cancelled")
}

pub(crate) fn process_inventory_until(
    should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<ProcessInfo>>> {
    inventory_for_until(Stage::ChatInventory, should_yield)
}

pub(crate) fn inventory_for_until(
    purpose: Stage,
    should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<ProcessInfo>>> {
    capture_inventory(
        purpose,
        should_yield,
        None,
        parse_supervisor_process_inventory,
    )
    .map_err(|error| ProcessInventoryUnavailable(error).into())
}

#[derive(Default)]
pub(super) struct Inspection {
    pub(super) launched: Option<Instant>,
    pub(super) uncollected: Option<std::process::Child>,
}

pub(super) fn capture_inventory<T>(
    purpose: Stage,
    should_yield: impl FnMut() -> bool,
    inspection: Option<&mut Inspection>,
    decode: impl FnOnce(&[u8]) -> Result<T>,
) -> Result<Option<T>> {
    let timer = purpose.start();
    let result = inspect_ps(
        Command::new("/bin/ps").args(["-axo", "pid=,ppid=,pgid=,lstart=,comm="]),
        StdDuration::from_secs(2),
        4 * 1024 * 1024,
        should_yield,
        inspection,
    )
    .and_then(|bytes| bytes.as_deref().map(decode).transpose());
    timer.finish(match &result {
        Ok(Some(_)) => Outcome::Ok,
        Ok(None) => Outcome::Unknown,
        Err(_) => Outcome::Failed,
    });
    result
}

pub(crate) fn bounded_ps_output(
    command: &mut Command,
    timeout: StdDuration,
    limit: usize,
) -> Result<Vec<u8>> {
    bounded_ps_output_until(command, timeout, limit, || false)?
        .context("Process inspection was cancelled")
}

fn bounded_ps_output_until(
    command: &mut Command,
    timeout: StdDuration,
    limit: usize,
    should_yield: impl FnMut() -> bool,
) -> Result<Option<Vec<u8>>> {
    inspect_ps(command, timeout, limit, should_yield, None)
}

fn inspect_ps(
    command: &mut Command,
    timeout: StdDuration,
    limit: usize,
    mut should_yield: impl FnMut() -> bool,
    mut inspection: Option<&mut Inspection>,
) -> Result<Option<Vec<u8>>> {
    use std::process::Stdio;
    if inspection.is_some() && should_yield() {
        return Ok(None);
    }
    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("start process inspection")?;
    if let Some(scan) = inspection.as_deref_mut() {
        scan.launched = Some(Instant::now());
    }
    let result = (|| -> Result<Option<Vec<u8>>> {
        let mut stdout = child
            .stdout
            .take()
            .context("missing process inspection pipe")?;
        set_nonblocking(&stdout)?;
        let mut output = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut eof = false;
        loop {
            if should_yield() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                bail!("process inspection deadline elapsed")
            }
            if !eof {
                match stdout.read(&mut buffer) {
                    Ok(0) => eof = true,
                    Ok(count) => {
                        if output.len().saturating_add(count) > limit {
                            bail!("process inspection output exceeded its limit")
                        }
                        output.extend_from_slice(&buffer[..count]);
                        continue;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error.into()),
                }
            }
            if let Some(status) = child.try_wait()? {
                if !status.success() {
                    bail!("process inspection failed: {status}")
                }
                if eof {
                    return Ok(Some(output));
                }
            }
            std::thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(StdDuration::from_millis(5)),
            );
        }
    })();
    if !matches!(result, Ok(Some(_))) {
        let stopped = child.kill();
        if let Some(scan) = inspection {
            let status = match stopped {
                Ok(()) => child.wait().map(Some),
                Err(_) => child.try_wait(),
            };
            if !matches!(status, Ok(Some(_))) {
                scan.uncollected = Some(child);
            }
        } else {
            let _ = child.wait();
        }
    }
    result
}

pub(crate) fn parse_supervisor_process_inventory(bytes: &[u8]) -> Result<Vec<ProcessInfo>> {
    parse_process_rows(&String::from_utf8_lossy(bytes), Vec::new())
}

pub(super) fn parse_process_rows(
    input: &str,
    mut processes: Vec<ProcessInfo>,
) -> Result<Vec<ProcessInfo>> {
    for line in input.lines().filter(|line| !line.trim().is_empty()) {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() < 9
            || fields[..8]
                .iter()
                .any(|field| field.contains(char::REPLACEMENT_CHARACTER))
        {
            bail!("process inventory contained a malformed row")
        }
        let (Ok(pid), Ok(ppid), Ok(pgid)) =
            (fields[0].parse(), fields[1].parse(), fields[2].parse())
        else {
            bail!("process inventory contained an unparseable identity row")
        };
        processes.push(ProcessInfo {
            pid,
            ppid,
            pgid,
            start: fields[3..8].join(" "),
            command: fields[8..].join(" "),
        });
    }
    if processes.is_empty() {
        bail!("process inventory returned no parseable processes")
    }
    Ok(processes)
}

pub fn system_boot_identity() -> Result<String> {
    let linux = std::path::Path::new("/proc/sys/kernel/random/boot_id");
    if linux.is_file() {
        let value = std::fs::read_to_string(linux)?;
        let value =
            uuid::Uuid::parse_str(value.trim()).context("Linux boot identity is not a UUID")?;
        if value.is_nil() {
            bail!("Linux boot identity is invalid")
        }
        return Ok(format!("linux:{value}"));
    }
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
        .context("read operating-system boot identity")?;
    let value = String::from_utf8(output.stdout)?.trim().to_owned();
    if !output.status.success() || value.is_empty() {
        bail!("operating-system boot identity is unavailable")
    }
    let value =
        uuid::Uuid::parse_str(&value).context("macOS boot session identity is not a UUID")?;
    if value.is_nil() {
        bail!("macOS boot session identity is invalid")
    }
    Ok(format!("darwin:bootsessionuuid:{value}"))
}

pub fn boot_identity_proves_reboot(recorded: &str, current: &str) -> bool {
    fn comparable(value: &str) -> Option<(&str, uuid::Uuid)> {
        let (platform, raw) = if let Some(raw) = value.strip_prefix("linux:") {
            ("linux", raw)
        } else {
            ("darwin", value.strip_prefix("darwin:bootsessionuuid:")?)
        };
        let identity = uuid::Uuid::parse_str(raw).ok()?;
        (!identity.is_nil()).then_some((platform, identity))
    }
    matches!((comparable(recorded), comparable(current)),
        (Some((recorded_platform, recorded_id)), Some((current_platform, current_id)))
            if recorded_platform == current_platform && recorded_id != current_id)
}

pub(crate) fn discover_processes(
    root_pid: Option<u32>,
    process_group_id: Option<i32>,
    inventory: &[ProcessInfo],
    previously_observed: &[ProcessInfo],
) -> Vec<ProcessInfo> {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let mut known = previously_observed
        .iter()
        .map(|process| (process.pid, process.start.clone()))
        .collect::<HashMap<_, _>>();
    if let Some(root) = root_pid {
        if let Some(process) = by_pid.get(&root) {
            known.insert(process.pid, process.start.clone());
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let in_group = process_group_id == Some(process.pgid);
            let parent_known = by_pid
                .get(&process.ppid)
                .and_then(|parent| known.get(&parent.pid).map(|start| start == &parent.start))
                .unwrap_or(false);
            if (in_group || parent_known) && known.get(&process.pid) != Some(&process.start) {
                known.insert(process.pid, process.start.clone());
                changed = true;
            }
        }
    }
    inventory
        .iter()
        .filter(|process| known.get(&process.pid) == Some(&process.start))
        .cloned()
        .collect()
}

pub(super) fn dedicated_group(pid: u32, group: i32) -> bool {
    // SAFETY: getpgrp only reads the calling process's group.
    group > 1 && i32::try_from(pid) == Ok(group) && group != unsafe { libc::getpgrp() }
}

fn matches_group_leader(leader: &ProcessGenerationAnchor, row: &ProcessInfo) -> bool {
    row.pid == leader.pid
        && row.ppid == std::process::id()
        && row.pgid == leader.process_group_id
        && dedicated_group(leader.pid, leader.process_group_id)
        && same_process_start(&row.start, &leader.native_start_marker)
}

/// Blocking evidence only. Signals require `matches_group_leader`.
pub(crate) fn original_group_may_remain<'a>(
    leader: &ProcessGenerationAnchor,
    mut inventory: impl Iterator<Item = (u32, i32, &'a str)>,
) -> bool {
    dedicated_group(leader.pid, leader.process_group_id)
        && inventory.all(|(pid, group, start)| {
            pid != leader.pid
                || (group == leader.process_group_id
                    && same_process_start(start, &leader.native_start_marker))
        })
}

pub(super) fn retain_members<'a>(
    known: &mut HashMap<u32, String>,
    leader: &ProcessGenerationAnchor,
    process_group_id: i32,
    inventory: &'a [ProcessInfo],
) -> Vec<&'a ProcessInfo> {
    let by_pid = inventory
        .iter()
        .map(|process| (process.pid, process))
        .collect::<HashMap<_, _>>();
    let is_known = |known: &HashMap<u32, String>, process: &ProcessInfo| {
        known
            .get(&process.pid)
            .is_some_and(|start| same_process_start(start, &process.start))
    };
    // A reparented member can leave the group later. Retain its generation
    // unless another process now holds the leader's PID.
    let original_group = leader.process_group_id == process_group_id
        && !leader.boot_identity.trim().is_empty()
        && original_group_may_remain(
            leader,
            inventory
                .iter()
                .map(|row| (row.pid, row.pgid, row.start.as_str())),
        );
    let mut changed = true;
    while changed {
        changed = false;
        for process in inventory {
            let parent_known = by_pid
                .get(&process.ppid)
                .is_some_and(|parent| is_known(known, parent));
            let in_group = original_group && process.pgid == leader.process_group_id;
            if (parent_known || in_group) && !is_known(known, process) {
                known.insert(process.pid, process.start.clone());
                changed = true;
            }
        }
    }
    inventory
        .iter()
        .filter(|process| is_known(known, process))
        .collect()
}

pub(crate) fn child_group_current(
    leader: &ProcessGenerationAnchor,
    unreaped_pid: Option<u32>,
    boot: &str,
    inventory: &[ProcessInfo],
) -> bool {
    unreaped_pid == Some(leader.pid)
        && leader.boot_identity == boot
        && inventory
            .iter()
            .any(|row| matches_group_leader(leader, row))
}
