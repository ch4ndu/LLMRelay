use super::{
    valid_usage_id, CapacityFailureKind, CapacityFileIdentity, CapacityHistoryFailure,
    CodexResponseUsage, UsageHistoryRead, CAPACITY_RECORD_BYTES, CAPACITY_TAIL_BYTES,
    SOURCE_VERSION,
};
use std::ffi::{CStr, CString};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

pub(crate) fn capacity_history_root() -> Option<PathBuf> {
    if std::env::var_os("CODEX_HOME").is_some() {
        return None;
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".codex/sessions"))
}

pub(super) fn capacity_history_parent(root: &Path, path: &Path) -> Option<(fs::File, CString)> {
    use std::path::Component;
    let normal = |path: &Path| {
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
            && path.components().collect::<PathBuf>().as_os_str() == path.as_os_str()
    };
    if !normal(root) || !normal(path) || !path.starts_with(root) || path == root {
        return None;
    }
    let mut directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/")
        .ok()?;
    for part in path.parent()?.components().skip(1) {
        let name = CString::new(part.as_os_str().as_bytes()).ok()?;
        directory = capacity_openat(&directory, &name, libc::O_DIRECTORY)?;
    }
    Some((directory, CString::new(path.file_name()?.as_bytes()).ok()?))
}

pub(super) fn capacity_openat(directory: &fs::File, name: &CStr, flags: i32) -> Option<fs::File> {
    // The directory FD and NUL-terminated name stay alive through openat; only
    // a successful, newly owned FD is transferred to File.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC | flags,
        )
    };
    if fd < 0 {
        return None;
    }
    Some(unsafe { fs::File::from_raw_fd(fd) })
}

pub(super) fn capacity_history_unchanged(
    root: &Path,
    path: &Path,
    file: &fs::File,
    before: &CapacityFileIdentity,
) -> Option<()> {
    if CapacityFileIdentity::from_metadata(&file.metadata().ok()?).as_ref() != Some(before) {
        return None;
    }
    let (directory, name) = capacity_history_parent(root, path)?;
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    // fstatat initializes the buffer only on success. Rewalk without following
    // symlinks before comparing the named file to the original descriptor.
    let status = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            metadata.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status != 0 {
        return None;
    }
    let metadata = unsafe { metadata.assume_init() };
    (metadata.st_mode & libc::S_IFMT == libc::S_IFREG
        && metadata.st_dev as u64 == before.device
        && metadata.st_ino == before.inode
        && metadata.st_size as u64 == before.bytes
        && metadata.st_mtime == before.modified_seconds
        && metadata.st_mtime_nsec == before.modified_nanos
        && metadata.st_ctime == before.changed_seconds
        && metadata.st_ctime_nsec == before.changed_nanos)
        .then_some(())
}

pub(crate) fn read_capacity_history(
    root: &Path,
    path: &Path,
    native_id: &str,
    turn_id: &str,
    cwd: &Path,
) -> Option<CapacityHistoryFailure> {
    let (directory, name) = capacity_history_parent(root, path)?;
    let mut file = capacity_openat(&directory, &name, 0)?;
    let identity = CapacityFileIdentity::from_metadata(&file.metadata().ok()?)?;
    let mut head = Vec::new();
    (&mut file)
        .take(CAPACITY_RECORD_BYTES as u64)
        .read_to_end(&mut head)
        .ok()?;
    let end = head.iter().position(|byte| *byte == b'\n')?;
    let meta: serde_json::Value = serde_json::from_slice(&head[..end]).ok()?;
    let payload = meta.get("payload")?;
    if meta.get("type")?.as_str()? != "session_meta"
        || payload.get("id")?.as_str()? != native_id
        || payload.get("session_id")?.as_str()? != native_id
        || payload.get("cli_version")?.as_str()? != SOURCE_VERSION
        || payload.get("source")?.as_str()? != "cli"
        || payload.get("originator")?.as_str()? != "codex-tui"
        || payload.get("thread_source")?.as_str()? != "user"
        || fs::canonicalize(payload.get("cwd")?.as_str()?).ok()? != cwd
    {
        return None;
    }
    let tail_start = identity.bytes.saturating_sub(CAPACITY_TAIL_BYTES - 1);
    file.seek(SeekFrom::Start(tail_start.saturating_sub(1)))
        .ok()?;
    let mut tail = Vec::new();
    (&mut file)
        .take(CAPACITY_TAIL_BYTES)
        .read_to_end(&mut tail)
        .ok()?;
    if tail.last() != Some(&b'\n') {
        return None;
    }
    // The first byte is lookbehind when clipped, keeping the entire tail read
    // within 1 MiB without mistaking a fragment for a complete record.
    let tail = if tail_start > 0 {
        let complete_start = if tail.first() == Some(&b'\n') {
            1
        } else {
            tail.iter().position(|byte| *byte == b'\n')? + 1
        };
        &tail[complete_start..]
    } else {
        tail.as_slice()
    };
    let kind = capacity_turn_complete(tail, turn_id)?;
    capacity_history_unchanged(root, path, &file, &identity)?;
    Some(CapacityHistoryFailure { identity, kind })
}

fn capacity_turn_complete(tail: &[u8], turn_id: &str) -> Option<CapacityFailureKind> {
    let mut started = false;
    let mut completed = None;
    for line in tail.strip_suffix(b"\n")?.split(|byte| *byte == b'\n') {
        if line.len() > CAPACITY_RECORD_BYTES {
            return None;
        }
        let record: serde_json::Value = serde_json::from_slice(line).ok()?;
        if record.get("type")?.as_str()? != "event_msg" {
            continue;
        }
        let event = record.get("payload")?;
        let kind = event.get("type")?.as_str()?;
        if !matches!(kind, "task_started" | "task_complete" | "turn_aborted") {
            continue;
        }
        if event.get("turn_id")?.as_str()? != turn_id {
            if started {
                return None;
            }
            continue;
        }
        match kind {
            "task_started" if !started => started = true,
            "task_complete" if started && completed.is_none() => {
                let tag = event.pointer("/error/codex_error_info")?.as_str()?;
                completed =
                    Some(serde_json::from_value(serde_json::Value::String(tag.to_owned())).ok()?);
            }
            _ => return None,
        }
    }
    completed
}

pub(crate) fn usage_history_identity(root: &Path, path: &Path) -> Option<CapacityFileIdentity> {
    let (directory, name) = capacity_history_parent(root, path)?;
    let file = capacity_openat(&directory, &name, 0)?;
    let identity = CapacityFileIdentity::from_metadata(&file.metadata().ok()?)?;
    capacity_history_unchanged(root, path, &file, &identity)?;
    Some(identity)
}

pub(crate) fn read_usage_history(
    root: &Path,
    path: &Path,
    native_id: &str,
    turn_id: &str,
    cwd: &Path,
    cached: Option<&CapacityFileIdentity>,
) -> Option<UsageHistoryRead> {
    if !valid_usage_id(native_id)
        || uuid::Uuid::parse_str(native_id).is_err()
        || !valid_usage_id(turn_id)
    {
        return None;
    }
    let (directory, name) = capacity_history_parent(root, path)?;
    let mut file = capacity_openat(&directory, &name, 0)?;
    let identity = CapacityFileIdentity::from_metadata(&file.metadata().ok()?)?;
    if cached == Some(&identity) {
        capacity_history_unchanged(root, path, &file, &identity)?;
        return Some(UsageHistoryRead::Unchanged);
    }
    let mut head = Vec::new();
    (&mut file)
        .take(CAPACITY_RECORD_BYTES as u64)
        .read_to_end(&mut head)
        .ok()?;
    let end = head.iter().position(|byte| *byte == b'\n')?;
    let meta: serde_json::Value = serde_json::from_slice(&head[..end]).ok()?;
    let payload = meta.get("payload")?;
    if meta.get("type")?.as_str()? != "session_meta"
        || payload.get("id")?.as_str()? != native_id
        || payload.get("session_id")?.as_str()? != native_id
        || payload.get("cli_version")?.as_str()? != SOURCE_VERSION
        || payload.get("source")?.as_str()? != "cli"
        || payload.get("originator")?.as_str()? != "codex-tui"
        || payload.get("thread_source")?.as_str()? != "user"
        || fs::canonicalize(payload.get("cwd")?.as_str()?).ok()? != cwd
    {
        return None;
    }
    let tail_start = identity.bytes.saturating_sub(CAPACITY_TAIL_BYTES - 1);
    file.seek(SeekFrom::Start(tail_start.saturating_sub(1)))
        .ok()?;
    let mut tail = Vec::new();
    (&mut file)
        .take(CAPACITY_TAIL_BYTES)
        .read_to_end(&mut tail)
        .ok()?;
    if tail.last() != Some(&b'\n') {
        return None;
    }
    let tail = if tail_start > 0 {
        let start = if tail.first() == Some(&b'\n') {
            1
        } else {
            tail.iter().position(|byte| *byte == b'\n')? + 1
        };
        &tail[start..]
    } else {
        tail.as_slice()
    };
    let responses = usage_responses(tail, native_id, turn_id)?;
    capacity_history_unchanged(root, path, &file, &identity)?;
    Some(UsageHistoryRead::Observed {
        identity,
        responses,
    })
}

fn usage_responses(tail: &[u8], native_id: &str, turn_id: &str) -> Option<Vec<CodexResponseUsage>> {
    let mut started = false;
    let mut responses = Vec::new();
    for line in tail.strip_suffix(b"\n")?.split(|byte| *byte == b'\n') {
        if line.len() > CAPACITY_RECORD_BYTES {
            return None;
        }
        let record: serde_json::Value = serde_json::from_slice(line).ok()?;
        let kind = record.get("type")?.as_str()?;
        if kind == "event_msg" && record.pointer("/payload/type")?.as_str()? == "task_started" {
            if record.pointer("/payload/turn_id")?.as_str()? == turn_id {
                if started {
                    return None;
                }
                started = true;
            } else if started {
                return None;
            }
        }
        if kind != "token_usage_record" || !started {
            continue;
        }
        let payload = record.get("payload")?.as_object()?;
        let id = |key| payload.get(key)?.as_str().filter(|id| valid_usage_id(id));
        let thread = id("thread_id")?;
        let session = id("session_id")?;
        let turn = id("turn_id")?;
        let root = id("root_turn_id")?;
        let response_id = id("response_id")?;
        if uuid::Uuid::parse_str(thread).is_err() || uuid::Uuid::parse_str(session).is_err() {
            return None;
        }
        if thread != native_id || session != native_id || turn != turn_id || root != turn_id {
            continue;
        }
        let usage = payload.get("usage")?.as_object()?;
        if usage
            .get("cache_write_input_tokens")
            .is_some_and(serde_json::Value::is_null)
        {
            return None;
        }
        let counters: crate::domain::ObservedUsageCounters =
            serde_json::from_value(serde_json::Value::Object(usage.clone())).ok()?;
        if !counters.valid() {
            return None;
        }
        responses.push(CodexResponseUsage {
            response_id: response_id.into(),
            counters,
        });
    }
    started.then_some(responses)
}
