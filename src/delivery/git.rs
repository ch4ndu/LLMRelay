use super::{digest, regular, ReviewFile};
use crate::workspace::{self, setup::Exclusions, RepositoryInfo};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const INVENTORY: u64 = 4 * 1024 * 1024;
const PACK: u64 = 128 * 1024 * 1024;

pub(super) struct Git {
    program: PathBuf,
    pub hook_client: Option<AppleGit>,
    pub fingerprint: String,
    pub identity: String,
    name: String,
    email: String,
    pub hooks: BTreeMap<String, Vec<u8>>,
    pub signing: bool,
}

pub(super) const HOOKS: [&str; 4] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
];

fn text(bytes: &[u8]) -> Result<&str> {
    let value = std::str::from_utf8(bytes)?.trim_end_matches('\n');
    ensure!(
        !value.is_empty() && !value.chars().any(char::is_control),
        "Cannot verify Git output."
    );
    Ok(value)
}

fn object(bytes: &[u8]) -> Result<&str> {
    let id = text(bytes)?;
    ensure!(
        id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Delivery currently needs a full SHA-1 Git object identity."
    );
    Ok(id)
}

fn temporary(dir: &Path) -> Result<File> {
    let path = dir.join(uuid::Uuid::new_v4().to_string());
    let file = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

// Use regular descriptors for bounded Git input and output, including pack data.
pub(super) fn output(
    command: &mut Command,
    dir: &Path,
    input: &[u8],
    limit: u64,
) -> Result<Vec<u8>> {
    let (success, bytes) = capture(command, dir, input, limit)?;
    ensure!(
        success,
        "Git refused private preparation. Check the repository or resolve conflicting changes."
    );
    Ok(bytes)
}

pub(super) fn capture(
    command: &mut Command,
    dir: &Path,
    input: &[u8],
    limit: u64,
) -> Result<(bool, Vec<u8>)> {
    capture_while(
        command,
        dir,
        input,
        limit,
        Duration::from_secs(20),
        || true,
        &mut Launch::default(),
    )
}

pub(super) struct Gate<'a> {
    pub handoff: &'a dyn Fn(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    pub running: &'a dyn Fn() -> bool,
}

#[derive(Default)]
pub(super) struct Launch<'a> {
    pub gate: Option<&'a Gate<'a>>,
    pub started: bool,
}

impl Launch<'_> {
    pub fn run<T>(&mut self, start: impl FnOnce() -> Result<T>) -> Result<T> {
        let mut start = Some(start);
        let mut child = None;
        let mut spawn = || {
            child = Some(start.take().context("Launch already attempted.")?()?);
            Ok(())
        };
        let result = match self.gate {
            Some(gate) => (gate.handoff)(&mut spawn),
            None => spawn(),
        };
        // Even an error releasing the guard cannot undo a successful spawn.
        if let Some(child) = child {
            self.started = true;
            return Ok(child);
        }
        result?;
        bail!("Launch withheld.")
    }
}

pub(super) fn capture_while(
    command: &mut Command,
    dir: &Path,
    input: &[u8],
    limit: u64,
    timeout: Duration,
    allowed: impl Fn() -> bool,
    launch: &mut Launch<'_>,
) -> Result<(bool, Vec<u8>)> {
    let mut data = temporary(dir)?;
    data.write_all(input)?;
    data.rewind()?;
    let mut captured = temporary(dir)?;
    command
        .stdin(data)
        .stdout(captured.try_clone()?)
        .stderr(Stdio::null());
    // Git also writes loose objects and packs. The response has its own smaller bound.
    super::runners::isolate_descriptors(command, limit.max(PACK))?;
    ensure!(allowed(), "Git operation stopped before launch.");
    let mut child = launch.run(|| {
        command
            .spawn()
            .context("Cannot start the reviewed Git client.")
    })?;
    let deadline = Instant::now() + timeout;
    let success = loop {
        if Instant::now() >= deadline
            || !allowed()
            || launch.gate.is_some_and(|gate| !(gate.running)())
        {
            super::runners::stop(&mut child)?;
            bail!("Git stopped or timed out. Refresh before continuing.");
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                ensure!(
                    status.code().is_some(),
                    "Git was interrupted. Refresh to check the outcome."
                );
                break status.success();
            }
            Ok(None) if captured.metadata().is_ok_and(|m| m.len() <= limit) => {
                std::thread::sleep(Duration::from_millis(5))
            }
            _ => {
                super::runners::stop(&mut child)?;
                bail!("Cannot confirm Git output within the preparation limit.");
            }
        }
    };
    captured.rewind()?;
    let mut bytes = Vec::new();
    captured.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() < limit as usize,
        "The Git result exceeds the preparation limit."
    );
    Ok((success, bytes))
}

fn service_git(program: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.current_dir(cwd)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

pub(super) fn inspect_binary(path: &Path) -> Result<(fs::Metadata, String)> {
    use sha2::{Digest, Sha256};

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.mode() & 0o022 == 0 && meta.len() <= PACK,
        "Cannot verify the service Git executable."
    );
    let mut hash = Sha256::new();
    let mut reader = file.take(PACK + 1);
    let mut buffer = [0; 32 * 1024];
    let mut total = 0;
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        total += count as u64;
    }
    ensure!(total == meta.len(), "The service Git executable changed.");
    Ok((meta, hex::encode(hash.finalize())))
}

pub(super) struct AppleGit {
    path: PathBuf,
    pin: String,
}

impl AppleGit {
    fn pin(path: &Path) -> Result<String> {
        ensure!(
            path.canonicalize()? == path,
            "The selected Apple Git location has an alias."
        );
        let (meta, digest) = inspect_binary(path)?;
        ensure!(
            (meta.uid() == 0 || meta.uid() == unsafe { libc::geteuid() })
                && meta.mode() & 0o7122 == 0o100,
            "Check the owner and permissions of the selected Apple Git."
        );
        crate::store::json_hash(&(
            meta.dev(),
            meta.ino(),
            meta.uid(),
            meta.mode(),
            meta.ctime(),
            meta.ctime_nsec(),
            digest,
        ))
    }

    fn verify(exec: &Path, scratch: &Path) -> Result<Self> {
        ensure!(
            exec.ends_with("usr/libexec/git-core"),
            "Unknown Apple Git installation."
        );
        let prefix = exec
            .parent()
            .and_then(Path::parent)
            .context("Unknown Apple Git installation.")?;
        let path = prefix.join("bin/git");
        let pin = Self::pin(&path)?;
        let mut verify = Command::new("/usr/bin/codesign");
        verify
            .env_clear()
            .current_dir(scratch)
            .args([
                "--verify",
                "--strict",
                r#"-R=anchor apple and identifier "com.apple.git""#,
            ])
            .arg(&path);
        output(&mut verify, scratch, &[], 64 * 1024)
            .context("Cannot verify the selected Apple Git signature and identity.")?;
        Ok(Self { path, pin })
    }

    // A user-installed tool can be replaced between signature verification and dispatch.
    fn verified_path(&self) -> Result<&Path> {
        ensure!(
            Self::pin(&self.path)? == self.pin,
            "The selected Apple Git changed. Review delivery again."
        );
        Ok(&self.path)
    }
}

fn config(program: &Path, repo: &RepositoryInfo, scratch: &Path) -> Result<(String, String, bool)> {
    // Inspect effective settings without the host runner's hooksPath override.
    let mut cmd = service_git(program, &repo.root);
    cmd.args(["config", "--includes", "-z", "--get-regexp",
        "^(user[.](name|email)|author[.]|committer[.]|commit[.]gpgsign|core[.](hookspath|sparsecheckout|splitindex)|extensions[.]|includeif[.])"]);
    let settings = output(&mut cmd, scratch, &[], 64 * 1024)
        .context("Check the configured Git name, email and local settings.")?;
    let mut name = None;
    let mut email = None;
    let mut signing = false;
    for entry in std::str::from_utf8(&settings)?.split_terminator('\0') {
        let (key, value) = entry
            .split_once('\n')
            .context("Review the Git configuration.")?;
        match key {
            "user.name" => name = Some(value),
            "user.email" => email = Some(value),
            "commit.gpgsign" | "core.sparsecheckout" | "core.splitindex"
                if matches!(
                    value.to_ascii_lowercase().as_str(),
                    "false" | "0" | "off" | "no"
                ) => {}
            "commit.gpgsign" => signing = true,
            "core.hookspath" => bail!("Custom hooksPath cannot be verified for local review commits. Review Git settings."),
            _ => bail!("Identity overrides or Git extensions prevent a verified local review commit."),
        }
    }
    let identity = |part: Option<&str>| -> Result<String> {
        let value = part.context("Configure a Git name and email before local review commits.")?;
        ensure!(
            !value.trim().is_empty()
                && value.trim() == value
                && value.len() <= 256
                && !value.contains(['<', '>'])
                && !value.chars().any(char::is_control),
            "The configured Git identity cannot be verified."
        );
        Ok(value.to_owned())
    };
    Ok((identity(name)?, identity(email)?, signing))
}

pub(super) fn hooks(repo: &RepositoryInfo) -> Result<BTreeMap<String, Vec<u8>>> {
    let hooks = repo.common_directory.join("hooks");
    let mut selected = BTreeMap::new();
    if !hooks.try_exists()? {
        return Ok(selected);
    }
    ensure!(
        hooks.canonicalize()? == hooks,
        "The hooks directory has an alias."
    );
    for (index, item) in fs::read_dir(hooks)?.enumerate() {
        ensure!(index < 96, "Too many Git hooks to verify.");
        let file = item?.path();
        if file.file_name().is_some_and(|s| s == "pre-push") {
            continue;
        }
        let meta = fs::symlink_metadata(&file)?;
        ensure!(meta.is_file(), "Review linked or nested Git hooks.");
        if file.extension().is_some_and(|ext| ext == "sample") || meta.mode() & 0o111 == 0 {
            continue;
        }
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .context("Unknown hook name.")?;
        ensure!(
            HOOKS.contains(&name),
            "Unsupported hooks, including reference-transaction, need separate review."
        );
        let bytes = regular(&file, 64 * 1024)?;
        ensure!(
            meta.mode() & 0o7122 == 0o100
                && bytes.starts_with(b"#!/bin/sh\n")
                && !bytes.contains(&0)
                && std::str::from_utf8(&bytes).is_ok(),
            "Only user-owned executable shell hooks are supported."
        );
        selected.insert(name.to_owned(), bytes);
    }
    Ok(selected)
}

impl Git {
    #[cfg(not(test))]
    pub(super) fn trusted_transport(&self) -> bool {
        self.program == Path::new("/usr/bin/git")
            || self.program.starts_with("/opt/homebrew/Cellar/git")
            || self.program.starts_with("/usr/local/Cellar/git")
    }

    pub fn inspect(repo: &RepositoryInfo, scratch: &Path, reviewed: Option<&str>) -> Result<Self> {
        let selected =
            std::env::split_paths(&std::env::var_os("PATH").context("Git PATH unavailable.")?)
                .map(|dir| dir.join("git"))
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
                })
                .context("The service Git client is missing.")?;
        ensure!(
            selected.is_absolute(),
            "Git must resolve to an absolute executable."
        );
        let program = selected.canonicalize()?;
        let apple_shim = program == Path::new("/usr/bin/git");
        let (metadata, program_digest) = inspect_binary(&program)?;
        if apple_shim {
            ensure!(metadata.uid() == 0, "Cannot verify the Apple Git shim.");
        }
        let query = |path: &Path, arg: &str| {
            output(service_git(path, scratch).arg(arg), scratch, &[], 64 * 1024)
        };
        let version = query(&program, "--version")?;
        let exec = PathBuf::from(text(&query(&program, "--exec-path")?)?);
        ensure!(
            exec.is_absolute(),
            "Git reported an invalid executable directory."
        );
        let exec = exec.canonicalize()?;
        let client = if apple_shim {
            Some(AppleGit::verify(&exec, scratch)?)
        } else {
            None
        };
        let fingerprint = crate::store::json_hash(&(
            &selected,
            &program,
            &version,
            &exec,
            program_digest,
            client.as_ref().map(|tool| &tool.path),
            client.as_ref().map(|tool| &tool.pin),
        ))?;
        if let Some(expected) = reviewed {
            ensure!(
                expected == fingerprint.as_str(),
                "The service Git changed. Review delivery again."
            );
        }
        let hook_client = if let Some(tool) = client {
            ensure!(
                query(tool.verified_path()?, "--version")? == version
                    && Path::new(text(&query(tool.verified_path()?, "--exec-path")?)?)
                        .canonicalize()?
                        == exec,
                "The service Git and its selected developer tools differ."
            );
            let commands = query(tool.verified_path()?, "--list-cmds=builtins")?;
            commands
                .split(|b| *b == b'\n')
                .any(|name| name == b"hook")
                .then_some(tool)
        } else {
            None
        };
        let (name, email, signing) = config(&program, repo, scratch)?;
        let identity = crate::store::json_hash(&(&name, &email))?;
        Ok(Self {
            program,
            hook_client,
            fingerprint,
            identity,
            name,
            email,
            hooks: hooks(repo)?,
            signing,
        })
    }

    pub fn private(&self, root: &Path, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(root)
            .env_clear()
            .env("HOME", root.parent().unwrap_or(root).join("home"))
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        cmd
    }

    pub fn hook_command(&self, root: &Path) -> Result<(Command, &Path)> {
        let client = self.hook_client.as_ref().context(
            "The reviewed service Git cannot run isolated hooks. Git 2.33 has no git hook run. Review a supported Apple Git before retrying.")?;
        let mut cmd = self.private(root, Path::new("/usr/bin/sandbox-exec"));
        cmd.env("GIT_AUTHOR_NAME", &self.name)
            .env("GIT_AUTHOR_EMAIL", &self.email)
            .env("GIT_COMMITTER_NAME", &self.name)
            .env("GIT_COMMITTER_EMAIL", &self.email)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "user.name")
            .env("GIT_CONFIG_VALUE_0", &self.name)
            .env("GIT_CONFIG_KEY_1", "user.email")
            .env("GIT_CONFIG_VALUE_1", &self.email);
        Ok((cmd, client.verified_path()?))
    }

    pub(super) fn private_git(&self, root: &Path) -> Result<Command> {
        let program = match &self.hook_client {
            Some(client) => client.verified_path()?,
            None => self.program.as_path(),
        };
        Ok(self.private(root, program))
    }

    pub fn run(&self, root: &Path, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = self.private_git(root)?;
        cmd.args(["-c", "core.hooksPath=/dev/null"]).args(args);
        output(
            &mut cmd,
            root.parent().context("Missing private storage.")?,
            &[],
            INVENTORY,
        )
    }

    pub fn check_staged(&self, root: &Path, index: &Path, tree: &str) -> Result<()> {
        // A staged path can match the parent or the captured worktree. Never
        // discard a third version when installing the sealed index.
        let changes = |base: &str| -> Result<BTreeSet<Vec<u8>>> {
            let mut command = self.private_git(root)?;
            command.env("GIT_INDEX_FILE", index).args([
                "-c",
                "core.hooksPath=/dev/null",
                "diff-index",
                "--cached",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-only",
                "-z",
                base,
                "--",
            ]);
            let paths = output(
                &mut command,
                root.parent().context("Missing private storage.")?,
                &[],
                INVENTORY,
            )?;
            Ok(paths
                .split(|b| *b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| p.to_vec())
                .collect())
        };
        let staged = changes("HEAD")?;
        ensure!(staged.is_empty() || staged.is_disjoint(&changes(tree)?),
            "A staged file differs from the captured task files. Preserve that version and resolve the index before review.");
        Ok(())
    }

    pub fn tree(&self, root: &Path) -> Result<String> {
        Ok(object(&self.run(root, &["write-tree"])?)?.into())
    }

    pub fn verify_tree(
        &self,
        root: &Path,
        tree: &str,
        draft: &crate::snapshot::SnapshotManifest,
    ) -> Result<()> {
        let rows = self.run(root, &["ls-tree", "-rz", tree])?;
        let mut blobs = std::collections::BTreeMap::new();
        for row in std::str::from_utf8(&rows)?.split_terminator('\0') {
            let (info, path) = row.split_once('\t').context("Unknown review entry.")?;
            let (mode, id) = info
                .split_once(" blob ")
                .context("Unsupported review object.")?;
            ensure!(
                blobs.insert(path, (mode, object(id.as_bytes())?)).is_none(),
                "Duplicate review path."
            );
        }
        let mut ids = String::new();
        for entry in &draft.entries {
            if entry.deleted {
                ensure!(
                    !blobs.contains_key(entry.path.as_str()),
                    "A removed file is still present."
                );
                continue;
            }
            let (mode, id) = blobs
                .remove(entry.path.as_str())
                .context("A review file is missing.")?;
            ensure!(
                mode == if entry.mode & 0o100 != 0 {
                    "100755"
                } else {
                    "100644"
                },
                "Review mode changed."
            );
            ids.push_str(id);
            ids.push('\n');
        }
        ensure!(blobs.is_empty(), "The commit includes unreviewed files.");
        let data = output(
            self.private_git(root)?.args(["cat-file", "--batch"]),
            root,
            ids.as_bytes(),
            PACK,
        )?;
        let mut remaining = data.as_slice();
        for (entry, id) in draft.entries.iter().filter(|e| !e.deleted).zip(ids.lines()) {
            let header = format!("{id} blob {}\n", entry.bytes);
            let bytes = remaining
                .strip_prefix(header.as_bytes())
                .context("Review blob identity changed.")?;
            let (file, tail) = bytes
                .split_at_checked(usize::try_from(entry.bytes)?)
                .context("Incomplete review blob.")?;
            ensure!(
                entry.hash.as_ref() == Some(&digest(file)),
                "Review content changed."
            );
            remaining = tail
                .strip_prefix(b"\n")
                .context("Incomplete review object.")?;
        }
        ensure!(remaining.is_empty(), "Unexpected review content.");
        Ok(())
    }

    pub(super) fn private_merge(&self, root: &Path) -> Result<Command> {
        let mut cmd = self.private_git(root)?;
        cmd.env("GIT_AUTHOR_NAME", &self.name)
            .env("GIT_AUTHOR_EMAIL", &self.email)
            .env("GIT_COMMITTER_NAME", &self.name)
            .env("GIT_COMMITTER_EMAIL", &self.email)
            .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"]);
        Ok(cmd)
    }

    fn writer(&self, root: &Path) -> Result<Command> {
        let mut cmd = self.private_merge(root)?;
        cmd.args(["-c", "core.fsmonitor=false", "-c", "core.splitIndex=false"]);
        Ok(cmd)
    }

    pub fn expected_commit(
        &self,
        root: &Path,
        tree: &str,
        parent: &str,
        message: &str,
        time: i64,
    ) -> Result<String> {
        super::valid_message(message)?;
        let author = format!("{} <{}> {time} +0000", self.name, self.email);
        let payload = format!(
            "tree {tree}\nparent {parent}\nauthor {author}\ncommitter {author}\n\n{message}\n"
        );
        let bytes = output(
            self.writer(root)?
                .args(["hash-object", "-t", "commit", "--stdin"]),
            root,
            payload.as_bytes(),
            INVENTORY,
        )?;
        Ok(object(&bytes)?.to_owned())
    }

    pub fn commit(
        &self,
        root: &Path,
        tree: &str,
        parent: &str,
        message: &str,
        time: i64,
    ) -> Result<String> {
        ensure!(
            !self.signing,
            "The configured signer has no authorized private channel."
        );
        super::valid_message(message)?;
        ensure!(self.tree(root)? == tree, "The reviewed tree changed.");
        let data = format!("{message}\n");
        let id = output(
            self.writer(root)?
                .env("GIT_AUTHOR_DATE", format!("@{time} +0000"))
                .env("GIT_COMMITTER_DATE", format!("@{time} +0000"))
                .args(["commit-tree", tree, "-p", parent]),
            root,
            data.as_bytes(),
            INVENTORY,
        )?;
        let id = object(&id)?;
        self.verify_commit(root, id, tree, parent, message)?;
        Ok(id.to_owned())
    }

    pub fn verify_commit(
        &self,
        root: &Path,
        id: &str,
        tree: &str,
        parent: &str,
        message: &str,
    ) -> Result<()> {
        let logged = self.run(root, &["log", "-1", "--format=%B", id])?;
        ensure!(
            std::str::from_utf8(&logged)?.trim_end() == message,
            "The created message differs from the reviewed message."
        );
        let bound = self.run(root, &["log", "-1", "--format=%T %P", id])?;
        let identity = self.run(
            root,
            &["log", "-1", "--format=%an%x00%ae%x00%cn%x00%ce", id],
        )?;
        ensure!(
            text(&bound)? == format!("{tree} {parent}")
                && std::str::from_utf8(&identity)?.trim_end_matches('\n')
                    == format!("{0}\0{1}\0{0}\0{1}", self.name, self.email),
            "The commit's identity, parent or tree changed."
        );
        Ok(())
    }

    // Unlike import (promotion), the destination here is only the private store.
    pub(super) fn copy_objects(
        &self,
        root: &Path,
        objects: &Path,
        ids: &BTreeSet<String>,
    ) -> Result<()> {
        let list = ids
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let read = |args: &[&str], limit| {
            output(
                self.private_git(root)?
                    .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects)
                    .args(args),
                root,
                list.as_bytes(),
                limit,
            )
        };
        let sizes = read(&["cat-file", "--batch-check=%(objectsize)"], INVENTORY)?;
        let mut total = 0u64;
        for size in std::str::from_utf8(&sizes)?.lines() {
            total = total
                .checked_add(size.parse()?)
                .context("Invalid Git object size.")?;
        }
        ensure!(
            total < PACK && crate::database::available_capacity(root)? > total * 4 + PACK,
            "The comparison needs more private storage or a smaller review history."
        );
        let pack = read(
            &[
                "pack-objects",
                "--stdout",
                "--no-reuse-delta",
                "--no-reuse-object",
                "--window=0",
                "--threads=1",
            ],
            PACK,
        )?;
        output(
            self.private_git(root)?.args(["unpack-objects", "-q"]),
            root,
            &pack,
            PACK,
        )?;
        Ok(())
    }

    pub fn import(
        &self,
        root: &Path,
        repo: &RepositoryInfo,
        tree: &str,
        commit: &str,
    ) -> Result<()> {
        let rows = self.run(root, &["ls-tree", "-rtz", tree])?;
        let mut ids = BTreeSet::from([commit, tree]);
        for row in std::str::from_utf8(&rows)?.split_terminator('\0') {
            ids.insert(object(
                row.split_whitespace()
                    .nth(2)
                    .context("Unknown tree entry.")?
                    .as_bytes(),
            )?);
        }
        let list = ids.into_iter().collect::<Vec<_>>().join("\n") + "\n";
        let pack = output(
            self.writer(root)?.args([
                "pack-objects",
                "--stdout",
                "--no-reuse-delta",
                "--no-reuse-object",
                "--window=0",
                "--threads=1",
            ]),
            root,
            list.as_bytes(),
            PACK,
        )?;
        let objects = repo.common_directory.join("objects");
        ensure!(
            objects.canonicalize()? == objects,
            "Review the Git object store."
        );
        for directory in fs::read_dir(&objects)? {
            let entry = directory?;
            ensure!(
                entry.file_type()?.is_dir() && entry.path().canonicalize()? == entry.path(),
                "The object store contains a linked or unsupported entry."
            );
        }
        output(
            self.writer(root)?
                .env("GIT_OBJECT_DIRECTORY", objects)
                .args(["unpack-objects", "-q"]),
            root,
            &pack,
            PACK,
        )?;
        Ok(())
    }

    pub fn publish_ref(
        &self,
        root: &Path,
        repo: &RepositoryInfo,
        branch: &str,
        commit: &str,
        parent: &str,
    ) -> Result<()> {
        output(
            self.writer(root)?
                .env("GIT_DIR", &repo.common_directory)
                .env("GIT_WORK_TREE", &repo.root)
                .args([
                    "update-ref",
                    "--no-deref",
                    &format!("refs/heads/{branch}"),
                    commit,
                    parent,
                ]),
            root,
            &[],
            INVENTORY,
        )?;
        Ok(())
    }

    pub fn verify_local(
        &self,
        repo: &RepositoryInfo,
        scratch: &Path,
        commit: &str,
        tree: &str,
        parent: &str,
    ) -> Result<()> {
        let actual = output(
            self.writer(scratch)?
                .env("GIT_DIR", &repo.common_directory)
                .args(["log", "-1", "--format=%H %T %P", commit]),
            scratch,
            &[],
            512,
        )?;
        ensure!(
            text(&actual)? == format!("{commit} {tree} {parent}"),
            "The imported local review commit has a different parent or tree."
        );
        Ok(())
    }

    pub fn verify_inventory(
        &self,
        root: &Path,
        files: &[ReviewFile],
        excluded: &Exclusions,
    ) -> Result<()> {
        let paths = |args: &[&str]| -> Result<BTreeSet<String>> {
            let bytes = self.run(root, args)?;
            Ok(std::str::from_utf8(&bytes)?
                .split_terminator('\0')
                .map(str::to_owned)
                .collect())
        };
        let edits = files
            .iter()
            .map(|file| file.path.clone())
            .collect::<BTreeSet<_>>();
        let staged = paths(&[
            "diff",
            "--cached",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
            "HEAD",
            "--",
        ])?;
        let dirty = paths(&[
            "diff",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
            "--",
        ])?;
        ensure!(
            staged == edits
                && dirty.is_subset(&edits)
                && paths(&["ls-files", "--others", "-z"])? == excluded.paths,
            "The private copy contains unexpected changes or unreviewed files."
        );
        Ok(())
    }

    pub fn base(
        &self,
        repo: &RepositoryInfo,
        root: &Path,
        extra: &[&str],
        excluded: &Exclusions,
        checkout: bool,
    ) -> Result<BTreeSet<String>> {
        let scratch = root.parent().context("Missing private storage.")?;
        let branch = repo
            .branch
            .as_deref()
            .context("Check out a local branch.")?;
        self.run(
            root,
            &["init", "-q", "--template=", "--initial-branch", branch],
        )?;
        // Import only this committed tree, never the live index, checkout or refs.
        let from_objects = |args: &[&str], input: &[u8], limit| {
            let mut cmd = self.private_git(root)?;
            cmd.env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                repo.common_directory.join("objects"),
            )
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args);
            output(&mut cmd, scratch, input, limit)
        };
        let tree = from_objects(&["rev-parse", &format!("{}^{{tree}}", repo.head)], &[], 128)?;
        let mut ids = BTreeSet::from([object(repo.head.as_bytes())?, object(&tree)?]);
        let rows = from_objects(&["ls-tree", "-rltz", &repo.head], &[], INVENTORY)?;
        let mut paths = BTreeSet::new();
        let mut attribute_paths = Vec::new();
        let mut total = 0u64;
        for row in std::str::from_utf8(&rows)?.split_terminator('\0') {
            let (header, path) = row.split_once('\t').context("Unknown Git tree entry.")?;
            let fields = header.split_whitespace().collect::<Vec<_>>();
            ensure!(
                fields.len() == 4
                    && matches!(fields[0], "100644" | "100755" | "040000")
                    && super::safe_path(path)
                    && paths.insert(path.to_ascii_lowercase())
                    && !excluded
                        .paths
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(path))
                    && paths.len() <= 8192,
                "Unsupported path, alias, link or mode in the project."
            );
            if fields[1] == "blob" {
                attribute_paths.push(path);
                let bytes = fields[3].parse::<u64>()?;
                ensure!(
                    bytes <= crate::snapshot::FILE_LIMIT,
                    "A project file exceeds the private copy limit."
                );
                total = total
                    .checked_add(bytes)
                    .context("Private tree size overflow.")?;
            }
            ids.insert(object(fields[2].as_bytes())?);
        }
        ensure!(
            total <= crate::snapshot::SNAPSHOT_LIMIT
                && crate::database::available_capacity(root)? > total * 3 + PACK,
            "The project is too large or space for its private copy is unavailable."
        );
        let mut list = ids.into_iter().collect::<Vec<_>>().join("\n");
        list.push('\n');
        let pack = from_objects(
            &[
                "pack-objects",
                "--stdout",
                "--no-reuse-delta",
                "--no-reuse-object",
                "--window=0",
                "--threads=1",
            ],
            list.as_bytes(),
            PACK,
        )?;
        let mut unpack = self.private_git(root)?;
        unpack.args(["unpack-objects", "-q"]);
        output(&mut unpack, scratch, &pack, PACK)?;
        self.run(root, &["update-ref", "HEAD", &repo.head])?;
        self.run(root, &["read-tree", &repo.head])?;
        attribute_paths.extend(extra.iter().copied());
        attribute_paths.extend(excluded.paths.iter().map(String::as_str));
        let mut attrs = self.private_git(root)?;
        attrs.args(["check-attr", "--cached", "--all", "-z", "--stdin"]);
        let input = if attribute_paths.is_empty() {
            String::new()
        } else {
            attribute_paths.join("\0") + "\0"
        };
        let values = output(&mut attrs, scratch, input.as_bytes(), INVENTORY)?;
        workspace::reservation::require_safe_attributes(&values)?;
        if checkout {
            self.run(root, &["checkout-index", "--all", "-u"])?;
        }
        if !self.hooks.is_empty() {
            let dir = root.join(".git/hooks");
            fs::create_dir(&dir)?;
            for (name, hook) in &self.hooks {
                fs::write(dir.join(name), hook)?;
                fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(paths)
    }
}
