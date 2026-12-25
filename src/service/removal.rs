use super::inventory::Listing;
use super::ownership::{Created, Entry, Origin};
use super::reset_state::{physical_database, Identity};
use super::*;
use anyhow::ensure;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    evidence: shutdown::Observation,
    ownership: String,
    entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ends: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_lock: Option<Identity>,
    excluded: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    changed: Vec<Origin>,
    next: usize,
    intent: bool,
    #[serde(skip)]
    current_origin: Option<Origin>,
    #[serde(skip)]
    verified: bool,
    #[serde(skip)]
    last_parent: Option<(Identity, i64, i64)>,
}

impl Plan {
    pub fn review(
        home: &Path,
        paths: &InstancePaths,
        evidence: &shutdown::Observation,
        journal: &reset::Journal,
        deadline: Instant,
    ) -> Result<Self> {
        crate::delivery::reconcile::require_settled(paths)?;
        let instances = crate::config::instances_directory(home);
        ensure!(
            paths.root.parent() == Some(instances.as_path())
                && (paths.root == instances.join("Default")
                    || paths
                        .root
                        .file_name()
                        .and_then(|v| v.to_str())
                        .is_some_and(|name| uuid::Uuid::parse_str(name)
                            .is_ok_and(|id| id.to_string() == name))),
            "Only app-managed instances can be reviewed for cleanup."
        );
        let saved = ownership::load(home, paths, evidence)?;
        let mut plan = Self {
            evidence: evidence.clone(),
            ownership: hash(&serde_json::to_vec(&saved)?),
            entries: Vec::new(),
            ends: Vec::new(),
            journal_lock: Some(journal.lock_identity(home, paths)?),
            excluded: saved.excluded.clone(),
            changed: Vec::new(),
            next: 0,
            intent: false,
            current_origin: None,
            verified: false,
            last_parent: None,
        };
        let backups = inventory::backups(home, paths, deadline)?;
        ensure!(
            !backups.backups.truncated && !backups.backup_directories.truncated,
            "Backup review is incomplete. Keep this folder."
        );
        for item in &backups.backups.items {
            let path = item.path.as_ref().context("Missing backup path.")?;
            if !saved.items.iter().any(|i| i.origin.path() == path) {
                ensure!(
                    item.state.as_deref() != Some("unavailable"),
                    "A backup is unreadable. Keep it."
                );
                plan.excluded.push(path.clone());
            }
        }
        let mut recorded = BTreeSet::new();
        for item in &saved.items {
            ensure!(
                recorded.len() + item.entries.len() < ownership::ENTRY_LIMIT
                    && item
                        .entries
                        .iter()
                        .all(|entry| recorded.insert(&entry.path)),
                "The task copies and backups overlap or exceed the cleanup limit."
            );
            plan.review_item(paths, item, &backups.backups, deadline)?;
        }
        let tree_entries = plan.entries.len();
        for file in &saved.private {
            ensure!(
                Entry::inspect(&file.path, true, deadline)? == *file,
                "A recorded private file changed. Keep this folder."
            );
            plan.add_file(file.clone());
        }
        let menu = reset::journal_directory(home, paths);
        let key = paths.root_key();
        for name in ["pending.json", "forms.json"] {
            if let Some(bytes) = reset::journal_bytes(&menu, name)? {
                let path = menu.join(name);
                if ownership::desktop_owned(name, &bytes, &key, evidence) {
                    let file = Entry::inspect(&path, true, deadline)?;
                    ensure!(
                        file.digest == Some(hash(&bytes)),
                        "Saved work changed during review."
                    );
                    plan.add_file(file);
                } else {
                    plan.excluded.push(path);
                }
            }
        }
        journal.recheck(home, paths)?;
        plan.verify_database(home, paths, deadline)?;
        let database = Entry::inspect(&paths.database, true, deadline)?;
        ensure!(
            database.identity == evidence.database,
            "Database identity changed."
        );
        plan.add_file(database);
        let unique: BTreeSet<_> = plan.entries.iter().map(|file| &file.path).collect();
        ensure!(
            unique.len() == plan.entries.len()
                && recorded.len() + plan.entries[tree_entries..].len() <= ownership::ENTRY_LIMIT
                && plan.changed.iter().flat_map(Origin::roots).all(|root| {
                    plan.entries
                        .iter()
                        .all(|entry| !entry.path.starts_with(root))
                }),
            "Cleanup paths overlap or exceed the review limit."
        );
        for entry in fs::read_dir(&paths.root)? {
            ensure!(
                plan.excluded.len() < 32 && Instant::now() < deadline,
                "Too many retained entries for a complete review. Keep this folder."
            );
            plan.excluded.push(entry?.path());
        }
        plan.excluded.push(menu);
        plan.excluded.sort();
        plan.excluded.dedup();
        ensure!(
            serde_json::to_vec(&plan)?.len() <= 3 * 1024 * 1024 && Instant::now() < deadline,
            "The complete ownership review exceeds the recovery limit. Keep this folder."
        );
        plan.receipt(None)?;
        Ok(plan)
    }

    fn add_file(&mut self, file: Entry) {
        self.entries.push(file);
        self.ends.push(self.entries.len());
    }

    fn review_item(
        &mut self,
        paths: &InstancePaths,
        item: &Created,
        backups: &Listing,
        deadline: Instant,
    ) -> Result<()> {
        ensure!(Instant::now() < deadline, "Cleanup review timed out.");
        item.check_storage(paths)?;
        if let Origin::Backup { path, .. } = &item.origin {
            let backup = backups.items.iter().find(|i| i.path.as_ref() == Some(path));
            ensure!(
                backup.is_some() || absent(path)?,
                "The backup listing changed."
            );
            if backup.and_then(|i| i.state.as_deref()) != Some("recorded") {
                self.changed.push(item.origin.clone());
                return Ok(());
            }
        }
        match Self::seal_item(paths, item, deadline) {
            Ok(groups) => {
                for group in groups {
                    self.entries.extend(group);
                    self.ends.push(self.entries.len());
                }
            }
            Err(error) => {
                // The recorded copy fit the limit. Overflow on rescan proves it changed.
                let grew = matches!(&item.origin, Origin::Worktree { .. })
                    && error.is::<ownership::InventoryLimit>();
                if Instant::now() >= deadline || (!grew && ownership::incomplete_inventory(&error))
                {
                    return Err(error);
                }
                item.check_storage(paths)?;
                self.changed.push(item.origin.clone());
            }
        }
        Ok(())
    }

    fn seal_item(
        paths: &InstancePaths,
        item: &Created,
        deadline: Instant,
    ) -> Result<Vec<Vec<Entry>>> {
        for root in item.origin.roots() {
            let current = Entry::inspect(root, false, deadline)?;
            ensure!(
                item.entries.iter().any(|entry| entry.same_file(&current)),
                "The reviewed folder was replaced."
            );
        }
        let checked = Created::inspect(paths, item.origin.clone(), deadline)?;
        ensure!(
            checked.entries.len() == item.entries.len()
                && checked
                    .entries
                    .iter()
                    .zip(&item.entries)
                    .all(|(current, original)| {
                        current.same_file(original)
                            && (current.bytes == original.bytes
                                || matches!(&item.origin, Origin::Worktree { path, .. }
                            if current.path.starts_with(path) && current.path != path.join(".git")))
                    }),
            "A task copy, backup or Git registration changed."
        );
        // Publish neither half of a worktree until both have been sealed.
        item.origin
            .roots()
            .map(|root| Self::seal_tree(item, root, deadline))
            .collect()
    }

    fn seal_tree(item: &Created, root: &Path, deadline: Instant) -> Result<Vec<Entry>> {
        let mut group = Vec::new();
        for entry in item
            .entries
            .iter()
            .filter(|entry| entry.path.starts_with(root))
        {
            let sealed = Entry::inspect(&entry.path, true, deadline)?;
            ensure!(
                entry.same_file(&sealed),
                "An app-created file was replaced."
            );
            if let Origin::Backup {
                path,
                digest,
                manifest,
            } = &item.origin
            {
                if !entry.directory {
                    let expected = if entry.path == path.join("database.sqlite3") {
                        digest
                    } else {
                        manifest
                    };
                    ensure!(
                        sealed.digest.as_ref() == Some(expected),
                        "The backup contents changed."
                    );
                }
            }
            group.push(sealed);
        }
        ensure!(
            group
                .last()
                .is_some_and(|entry| entry.path == root && entry.directory),
            "Missing cleanup root."
        );
        Ok(group)
    }

    fn verify_database(&self, home: &Path, paths: &InstancePaths, deadline: Instant) -> Result<()> {
        let db = physical_database(paths, deadline)?;
        let proof = shutdown::verify(home, paths, &db, self.evidence.generation.as_deref(), false)?;
        ensure!(
            proof == self.evidence
                && db.committed_wal_bytes == Some(0)
                && !paths.database.with_extension("sqlite3-wal").try_exists()?
                && !paths.database.with_extension("sqlite3-shm").try_exists()?,
            "Database or sidecars changed. Use a compatible shutdown before deleting."
        );
        Ok(())
    }

    pub fn receipt(&self, confirmation: Option<String>) -> Result<Value> {
        let mut targets = Listing::default();
        let mut remaining = Listing::default();
        let mut excluded = Listing::default();
        let mut start = 0;
        // Earlier v1 operations used one row per entry. They can be inspected
        // and cancelled but lack the journal lock required to resume cleanup.
        let ends = if self.ends.is_empty() {
            (1..=self.entries.len()).collect::<Vec<_>>()
        } else {
            self.ends.clone()
        };
        for end in ends {
            let group = self
                .entries
                .get(start..end)
                .context("Invalid cleanup group.")?;
            let root = group.last().context("Empty cleanup group.")?;
            let kind = if self.ends.is_empty() {
                if root.directory {
                    "directory"
                } else {
                    "file"
                }
            } else if root.directory {
                if root.path.parent()
                    == Some(self.evidence.root.join("artifacts/worktrees").as_path())
                {
                    "task_copy"
                } else if group
                    .iter()
                    .any(|entry| entry.path == root.path.join("manifest.json"))
                {
                    "backup"
                } else {
                    "git_registration"
                }
            } else {
                match root.path.file_name().and_then(|name| name.to_str()) {
                    Some("forms.json") => "drafts",
                    Some("pending.json") => "pending",
                    Some("agentpane.sqlite3") => "database",
                    Some("agentpane.jsonl") => "log",
                    _ if root
                        .path
                        .starts_with(self.evidence.root.join("transcripts")) =>
                    {
                        "transcript"
                    }
                    _ => "history_export",
                }
            };
            let list = |listing: &mut Listing, entries: &[Entry]| -> Result<()> {
                let bytes = entries.iter().try_fold(0_u64, |size, file| {
                    size.checked_add(file.bytes)
                        .context("Cleanup size overflow.")
                })?;
                let seal = if root.directory {
                    Some(hash(&serde_json::to_vec(entries)?))
                } else {
                    root.digest.clone()
                };
                listing.file(
                    kind,
                    &root.path,
                    Some(root.identity),
                    Some(bytes),
                    seal,
                    None,
                )
            };
            list(&mut targets, group)?;
            if self.next < end {
                list(&mut remaining, &self.entries[start.max(self.next)..end])?;
            }
            start = end;
        }
        ensure!(
            start == self.entries.len(),
            "Missing cleanup groups. Review deletion again."
        );
        for origin in &self.changed {
            let reason = match origin {
                Origin::Backup { .. } => {
                    "The backup or its manifest changed. Keep the entire backup."
                }
                Origin::Worktree { .. } => {
                    "The task copy or Git registration no longer matches the recorded files. Keep both, including any added files and links."
                }
            };
            for path in origin.roots() {
                excluded.file("retained", path, None, None, None, Some(reason))?;
            }
        }
        let key = hash(self.evidence.root.as_os_str().as_encoded_bytes());
        for path in &self.excluded {
            let reason = if path.ends_with("forms.json") || path.ends_with("pending.json") {
                "Unrecognized, damaged or differently bound saved work. This file will be kept."
            } else if path.ends_with(Path::new("Menu").join(&key)) {
                "Keep the request lock and unlisted files, including any unverified receipts."
            } else if path == &self.evidence.root.join("logs")
                || path == &self.evidence.root.join("transcripts")
            {
                "Keep any files without a verified service boot or recorded session and epoch."
            } else if path == &self.evidence.root.join("artifacts") {
                "Keep snapshots, unverified exports and files outside the listed task copies."
            } else {
                "Keep the original, shared or unverified contents outside the listed targets."
            };
            excluded.file("retained", path, None, None, None, Some(reason))?;
        }
        ensure!(
            !targets.truncated && !remaining.truncated && !excluded.truncated,
            "The deletion list is incomplete. Keep the folder."
        );
        Ok(
            json!({"confirmation":confirmation,"targets":targets,"excluded":excluded,
            "remaining":remaining,"complete":self.next == self.entries.len()}),
        )
    }

    pub fn check_lock(&self, identity: Identity) -> Result<()> {
        ensure!(
            self.journal_lock == Some(identity),
            "The reviewed request lock changed. Keep the remaining files."
        );
        Ok(())
    }

    pub fn can_resume(&self) -> bool {
        self.journal_lock.is_some() && !self.ends.is_empty()
    }

    pub fn check_journals(
        &self,
        directory: &Path,
        actual: [Option<&str>; 2],
        original: [Option<&str>; 2],
        supplied: Option<(&str, &str)>,
    ) -> Result<()> {
        for (i, name) in ["pending.json", "forms.json"].iter().enumerate() {
            let path = directory.join(name);
            let removed = self
                .entries
                .iter()
                .take(self.next)
                .any(|entry| entry.path == path && entry.digest.as_deref() == original[i]);
            let expected = if removed { None } else { original[i] };
            ensure!(
                actual[i] == expected,
                "Saved work changed. Review deletion again."
            );
            if let Some((pending, forms)) = supplied {
                let digest = [pending, forms][i];
                ensure!(
                    digest == expected.unwrap_or("absent")
                        || (removed && Some(digest) == original[i]),
                    "The saved request or drafts changed. Review them again."
                );
            }
        }
        Ok(())
    }

    fn group_end(&self) -> Result<usize> {
        self.ends
            .iter()
            .copied()
            .find(|end| *end > self.next && *end <= self.entries.len())
            .context("Invalid cleanup group.")
    }

    pub fn in_progress(&self) -> bool {
        self.intent
    }

    pub fn is_single_file(&self) -> bool {
        (self.next == 0 || self.ends.contains(&self.next)) && self.ends.contains(&(self.next + 1))
    }

    fn recheck(&mut self, home: &Path, paths: &InstancePaths, deadline: Instant) -> Result<()> {
        ensure!(
            self.entries.len() <= ownership::ENTRY_LIMIT
                && self
                    .entries
                    .last()
                    .is_some_and(|e| e.path == paths.database)
                && self.ends.last() == Some(&self.entries.len())
                && self.ends.windows(2).all(|pair| pair[0] < pair[1]),
            "Invalid cleanup position."
        );
        let saved = ownership::load(home, paths, &self.evidence)?;
        ensure!(
            self.ownership == hash(&serde_json::to_vec(&saved)?),
            "The ownership inventory changed. Review deletion again."
        );
        if !self.verified {
            self.verify_database(home, paths, deadline)?;
        }
        let mut allowed = BTreeMap::new();
        self.current_origin = None;
        let current = &self.entries[self.next];
        let mut changed = self.changed.iter().peekable();
        for item in &saved.items {
            ensure!(Instant::now() < deadline, "Cleanup review timed out.");
            item.check_storage(paths)?;
            if changed.next_if(|origin| *origin == &item.origin).is_some() {
                continue;
            }
            for entry in &item.entries {
                allowed.insert(&entry.path, entry);
                if entry.path == current.path {
                    self.current_origin = Some(item.origin.clone());
                }
            }
        }
        ensure!(changed.next().is_none(), "Unrecorded cleanup exclusion.");
        for file in &saved.private {
            allowed.insert(&file.path, file);
        }
        let menu = reset::journal_directory(home, paths);
        let remaining: BTreeSet<_> = self.entries[self.next..]
            .iter()
            .map(|file| &file.path)
            .collect();
        for (index, entry) in self.entries.iter().enumerate() {
            ensure!(Instant::now() < deadline, "Cleanup review timed out.");
            if entry.path == paths.database {
                ensure!(
                    entry.identity == self.evidence.database,
                    "Database identity changed."
                );
            } else if entry.path == menu.join("pending.json")
                || entry.path == menu.join("forms.json")
            {
                if index >= self.next {
                    let name = entry
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .context("Invalid journal name.")?;
                    let bytes =
                        reset::journal_bytes(&menu, name)?.context("Saved work disappeared.")?;
                    ensure!(
                        ownership::desktop_owned(name, &bytes, &paths.root_key(), &self.evidence)
                            && entry.digest == Some(hash(&bytes)),
                        "Saved work is no longer bound to this workspace."
                    );
                }
            } else {
                let original = allowed
                    .remove(&entry.path)
                    .context("Unrecorded cleanup path.")?;
                ensure!(
                    entry.same_file(original) && (original.digest.is_none() || original == entry),
                    "The cleanup list no longer matches its ownership record."
                );
            }
            if index < self.next {
                ensure!(
                    absent(&entry.path)?,
                    "A removed path was recreated. Review deletion again."
                );
                continue;
            }
            let checked = Entry::inspect(&entry.path, !self.verified, deadline)?;
            ensure!(
                checked.same_file(entry)
                    && checked.bytes == entry.bytes
                    && (self.verified || checked.digest == entry.digest),
                "A reviewed file was replaced or edited. No further files were removed."
            );
            if entry.directory {
                for child in fs::read_dir(&entry.path)? {
                    ensure!(
                        remaining.contains(&child?.path()) && Instant::now() < deadline,
                        "Another file appeared. Keep this directory."
                    );
                }
            }
        }
        ensure!(allowed.is_empty(), "The cleanup list is incomplete.");
        self.verified = true;
        Ok(())
    }

    // One durable intent covers one exact, ordered group. A lost reply can
    // advance only over its missing prefix. Every remaining file is rechecked.
    pub fn observe_progress(&mut self) -> Result<()> {
        if self.intent && self.can_resume() {
            let end = self.group_end()?;
            let mut next = self.next;
            while next < end && absent(&self.entries[next].path)? {
                next += 1;
            }
            // Directories follow their children. Trace each missing entry to
            // a surviving reviewed parent before counting any lost unlinks.
            let mut parents = BTreeMap::new();
            for entry in self.entries[self.next..next].iter().rev() {
                let parent = entry.path.parent().context("Missing cleanup parent.")?;
                if let std::collections::btree_map::Entry::Vacant(slot) = parents.entry(parent) {
                    let metadata = fs::symlink_metadata(parent)
                        .context("Reconnect the original storage to verify cleanup.")?;
                    verify_metadata(&metadata, true, false)?;
                    ensure!(
                        fs::canonicalize(parent)? == parent,
                        "Cleanup parent changed."
                    );
                    slot.insert(Identity::from(&metadata));
                }
                ensure!(
                    parents.get(parent) == Some(&entry.parent) && absent(&entry.path)?,
                    "The original cleanup folder is unavailable or changed."
                );
                if entry.directory {
                    parents.insert(entry.path.as_path(), entry.identity);
                }
            }
            self.next = next;
            self.intent = self.next < end;
        }
        Ok(())
    }

    pub fn prepare(
        &mut self,
        home: &Path,
        paths: &InstancePaths,
        deadline: Instant,
    ) -> Result<bool> {
        self.observe_progress()?;
        if self.next == self.entries.len() {
            for entry in &self.entries {
                ensure!(absent(&entry.path)?, "A removed file was recreated.");
            }
            return Ok(false);
        }
        ensure!(self.next < self.entries.len(), "Invalid cleanup position.");
        self.recheck(home, paths, deadline)?;
        self.intent = true;
        Ok(true)
    }

    pub fn remove_one(
        &mut self,
        home: &Path,
        paths: &InstancePaths,
        deadline: Instant,
    ) -> Result<PathBuf> {
        ensure!(
            self.intent && self.verified && paths.root != crate::config::default_root(home)?,
            "The workspace is selected or deletion was not confirmed."
        );
        let end = self.group_end()?;
        let entry = &self.entries[self.next];
        if let Some(origin) = &self.current_origin {
            origin.context_matches(paths)?;
            if let Origin::Worktree { path, admin, .. } = origin {
                if entry.path.starts_with(admin) {
                    ensure!(
                        absent(path)?,
                        "A task copy reappeared. Keep its Git registration."
                    );
                } else {
                    let link = path.join(".git");
                    if self.entries[self.next..end]
                        .binary_search_by(|file| link.cmp(&file.path))
                        .is_ok()
                    {
                        origin.validate(paths)?;
                    } else {
                        ensure!(absent(&link)?, "The detached Git link was replaced.");
                    }
                }
            }
            if self.next + 1 < end {
                let parent = entry.path.parent().context("Missing cleanup directory.")?;
                if self.last_parent != Some(parent_stamp(&fs::symlink_metadata(parent)?)) {
                    for child in fs::read_dir(parent)? {
                        let child = child?.path();
                        ensure!(
                            Instant::now() < deadline
                                && self.entries[self.next..end]
                                    .binary_search_by(|file| child.cmp(&file.path))
                                    .is_ok(),
                            "The reviewed directory changed. Keep the remaining files."
                        );
                    }
                }
            }
        } else if entry.path == paths.database {
            self.verify_database(home, paths, deadline)?;
        } else {
            verify_directory_chain(
                home,
                entry.path.parent().context("Missing private folder.")?,
            )?;
        }
        self.last_parent = Some(unlink(entry, deadline)?);
        self.next += 1;
        self.intent = self.next < end;
        Ok(entry.path.clone())
    }
}

fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn parent_stamp(metadata: &fs::Metadata) -> (Identity, i64, i64) {
    (
        Identity::from(metadata),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

fn unlink(entry: &Entry, deadline: Instant) -> Result<(Identity, i64, i64)> {
    unlink_reviewed(entry, deadline, None)
}

pub(super) fn unlink_reviewed(
    entry: &Entry,
    deadline: Instant,
    reviewed: Option<&ownership::ReviewedEntry>,
) -> Result<(Identity, i64, i64)> {
    let path = &entry.path;
    let parent = path.parent().context("Missing cleanup directory.")?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(parent)?;
    let metadata = directory.metadata()?;
    verify_metadata(&metadata, true, false)?;
    ensure!(
        entry.parent == reset_state::Identity::from(&metadata)
            && Entry::inspect(path, true, deadline)? == *entry,
        "The reviewed file or its directory changed."
    );
    let name = CString::new(
        path.file_name()
            .context("Missing file name.")?
            .as_encoded_bytes(),
    )?;
    let flags = if entry.directory {
        libc::AT_REMOVEDIR
    } else {
        0
    };
    ensure!(
        Instant::now() < deadline
            && Identity::from(&fs::symlink_metadata(path)?) == entry.identity
            && Identity::from(&fs::symlink_metadata(parent)?) == entry.parent,
        "The reviewed path changed before cleanup."
    );
    let _pin = reviewed.map(ownership::ReviewedEntry::pin).transpose()?;
    // SAFETY: a pinned parent descriptor and a single NUL-terminated name
    // stay valid across this call. Directories must already be empty.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("Could not remove this reviewed entry.");
    }
    directory.sync_all()?;
    ensure!(absent(path)?, "Another file appeared at the reviewed path.");
    Ok(parent_stamp(&directory.metadata()?))
}
