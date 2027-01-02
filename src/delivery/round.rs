//! A candidate remains provisional until the owned ref and its own index agree.
use super::*;
use crate::{
    snapshot::{self, SnapshotManifest},
    workspace::{branch::Owner, reservation},
};
use anyhow::bail;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub(crate) struct Policy {
    client: String,
    identity: String,
    pub(crate) hooks: BTreeMap<String, String>,
}

impl Policy {
    pub(crate) fn key(&self) -> Result<String> {
        json_hash(&("local-review-v5", self))
    }
    pub(super) fn inspect(git: &git::Git) -> Result<Self> {
        ensure!(!git.signing,"Signing is required but no protected signer is available. Local review commits are on hold.");
        ensure!(git.hooks.is_empty() || (git.hook_client.is_some() && cfg!(target_os="macos")
            && Path::new("/usr/bin/sandbox-exec").is_file()),
            "Local commit hooks require a verified Apple Git with git hook run and isolated execution. Review the service Git installation.");
        Ok(Self {
            client: git.fingerprint.clone(),
            identity: git.identity.clone(),
            hooks: git
                .hooks
                .iter()
                .map(|(k, v)| (k.clone(), digest(v)))
                .collect(),
        })
    }
}

pub(crate) fn policy(repo: &RepositoryInfo, scratch: &Path) -> Result<Policy> {
    Policy::inspect(&git::Git::inspect(repo, scratch, None)?)
}

pub(crate) fn observed_hooks(repo: &RepositoryInfo) -> Result<BTreeMap<String, String>> {
    Ok(git::hooks(repo)?
        .into_iter()
        .map(|(name, bytes)| (format!("AgentPane/hook/{name}"), digest(&bytes)))
        .collect())
}

const HOLD:&str="The local review commit cannot be verified. Keep this worktree and check its recovery details.";
const MARKER: &str = "agentpane-review";
const SUBJECT: &str = "Record task changes for review";
pub(super) const INPUT_SUBJECT: &str = "Record selected edits for task input";

// Approval predicts the object in a private index. Only a reserved attempt can import it.
pub(crate) fn input_commit(
    repo: &RepositoryInfo,
    storage: &Path,
    policy: &str,
    selection: &workspace::overlay::Selection,
    time: i64,
    approved: Option<&workspace::overlay::Input>,
    recheck: impl Fn() -> Result<()>,
) -> Result<workspace::overlay::Input> {
    use std::os::unix::fs::DirBuilderExt;
    let git = git::Git::inspect(repo, storage, None)?;
    ensure!(Policy::inspect(&git)?.key()? == policy && git.hooks.is_empty(),
        "Selected input needs unchanged Git settings and no local commit hooks. Use a committed start instead.");
    let root = storage.join(format!("input-{}", Uuid::new_v4()));
    ensure!(
        storage.canonicalize()? == storage && !storage.starts_with(&repo.root),
        "Check private input storage."
    );
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let _scratch = Scratch(root.clone());
    let paths = selection
        .versions
        .iter()
        .map(|v| v.edit.path.as_str())
        .collect::<Vec<_>>();
    ensure!(
        !paths.is_empty() && paths.len() == selection.contents.len(),
        "Missing selected versions."
    );
    git.base(repo, &root, &paths, &setup::Exclusions::default(), false)?;
    for (v, bytes) in selection.versions.iter().zip(&selection.contents) {
        let path = &v.edit.path;
        if let Some(mode) = &v.mode {
            ensure!(
                matches!(mode.as_str(), "100644" | "100755") && digest(bytes) == v.digest,
                "The selected version changed."
            );
            let hash = git::output(
                git.private_git(&root)?
                    .args(["hash-object", "-w", "--stdin"]),
                storage,
                bytes,
                128,
            )?;
            let blob = std::str::from_utf8(&hash)?.trim_end();
            ensure!(oid(blob), "Unknown input blob.");
            git.run(
                &root,
                &["update-index", "--add", "--cacheinfo", mode, blob, path],
            )?;
        } else {
            git.run(&root, &["update-index", "--force-remove", "--", path])?;
        }
    }
    let tree = git.tree(&root)?;
    let rows = git.run(&root, &["ls-tree", "-rltz", &tree, "--"])?;
    reservation::tree_inventory(&rows, &BTreeSet::new())?;
    let changed = git.run(
        &root,
        &[
            "diff-tree",
            "-r",
            "-z",
            "--no-renames",
            "--name-only",
            "--no-commit-id",
            &repo.head,
            &tree,
            "--",
        ],
    )?;
    let mut remaining = paths.iter().copied().collect::<BTreeSet<_>>();
    ensure!(
        remaining.len() == paths.len()
            && std::str::from_utf8(&changed)?
                .split_terminator('\0')
                .all(|path| remaining.remove(path))
            && remaining.is_empty(),
        "Review the exact selected paths. No other files can be included."
    );
    let commit = git.expected_commit(&root, &tree, &repo.head, INPUT_SUBJECT, time)?;
    let input = workspace::overlay::Input {
        parent: repo.head.clone(),
        commit,
        tree,
        time,
        files: selection.versions.clone(),
    };
    if let Some(expected) = approved {
        ensure!(
            expected == &input,
            "The reviewed input changed. Review the workspace again."
        );
        recheck()?;
        ensure!(
            git.commit(&root, &input.tree, &repo.head, INPUT_SUBJECT, time)? == input.commit,
            "The local input commit differs from approval."
        );
        let _write = snapshot::comparison::delivery::repository_lock(&repo.common_directory)?;
        recheck()?;
        git.import(&root, repo, &input.tree, &input.commit)?;
        git.verify_local(repo, &root, &input.commit, &input.tree, &repo.head)?;
    }
    Ok(input)
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Phase {
    Captured,
    Prepared,
    HookStarted,
    Refused,
    Edited,
    Creating,
    Created,
    Importing,
    Locking,
    Promoting,
    Promoted,
    Indexed,
    PostFailed,
    Confirmed,
}

#[derive(Serialize, Deserialize)]
struct Record {
    freeze: String,
    attempt: String,
    draft: String,
    source_key: String,
    original_index: String,
    index_matches_base: bool,
    canonical: Option<String>,
    binding: String,
    before: String,
    after: Option<String>,
    parent: String,
    tree: String,
    commit: String,
    subject: String,
    policy: String,
    files: Vec<ReviewFile>,
    index: Option<publication::Index>,
    phase: Phase,
    hooks_done: Vec<String>,
    progress: Vec<String>,
    session: Option<i32>,
    operation: Option<String>,
    scratch_identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit_time: Option<i64>,
}

fn scratch_identity(dir: &Path) -> Result<String> {
    let mut ids = Vec::new();
    for path in [
        dir.to_owned(),
        dir.join("tree"),
        dir.join("tree/.git"),
        dir.join("tree/.git/objects"),
        dir.join("home"),
    ] {
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && path.canonicalize()? == path,
            HOLD
        );
        ids.push((metadata.dev(), metadata.ino()));
    }
    ensure!(
        !dir.join("tree/.git/objects/info/alternates").try_exists()?,
        HOLD
    );
    json_hash(&(ids, digest(&regular(&dir.join("tree/.git/config"), 65536)?)))
}

fn source_key(db: &Connection, attempt: &str, freeze: &str) -> Result<String> {
    let (generation, plan, revision): (String, Option<String>, i64) = db.query_row(
        "SELECT f.source_role_generation_id,a.plan_hash,a.selected_checks_revision
         FROM freeze_intents f JOIN attempts a ON a.id=f.attempt_id
         WHERE f.id=?1 AND a.id=?2 AND f.state='capturing'",
        params![freeze, attempt],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if let Some((result, writer, session)) =
        crate::store::eligible_implementer_candidate(db, attempt, true)?
    {
        ensure!(writer == generation, HOLD);
        return json_hash(&(generation, plan, revision, result, session));
    }
    let binding:String=db.query_row("SELECT json_array(b.id,b.role_result_id,b.session_id,b.transcript_epoch,
        b.criteria_hash,b.evidence_hash,b.profile_binding_hash,b.selected_check_revision) FROM workflow_result_bindings b
        JOIN sessions s ON s.id=b.session_id AND s.role_generation_id=b.role_generation_id AND s.transcript_epoch=b.transcript_epoch
        WHERE b.attempt_id=?1 AND b.role_generation_id=?2 AND b.state='pending_quiescence'",
        params![attempt,generation],|r|r.get(0))?;
    json_hash(&(generation, revision, binding))
}

fn directory(admin: &Path, freeze: &str) -> Result<PathBuf> {
    let dir = admin.join(format!("agentpane-review-{}", Uuid::parse_str(freeze)?));
    ensure!(dir.canonicalize()? == dir, HOLD);
    Ok(dir)
}

fn load(admin: &Path, freeze: &str) -> Result<Record> {
    let data = regular(&directory(admin, freeze)?.join("record"), 2 * 1024 * 1024)?;
    let record: Record = serde_json::from_slice(&data)?;
    ensure!(
        record.freeze == freeze
            && regular(&admin.join(MARKER), 64)? == freeze.as_bytes()
            && record.files.len() <= snapshot::REVIEW_PATH_LIMIT
            && record.files.iter().all(|file| safe_path(&file.path))
            && record.progress.len() <= 32,
        HOLD
    );
    Ok(record)
}

pub(crate) fn check_marker(db: &Connection, attempt: &str, admin: &Path) -> Result<()> {
    let latest: Option<String> = db
        .query_row(
            "SELECT freeze_id FROM local_review_rounds
      WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1",
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(freeze) = latest {
        let record = load(admin, &freeze)?;
        ensure!(record.attempt==attempt && db.query_row("SELECT EXISTS(SELECT 1 FROM local_review_rounds
            WHERE freeze_id=?1 AND proof=?2 AND (snapshot_id IS NULL OR (commit_oid=?3 AND tree=?4 AND candidate_hash=?5 AND ?6)))",
            params![freeze,record.binding,record.commit,record.tree,record.canonical,record.phase==Phase::Confirmed],|r|r.get::<_,bool>(0))?,HOLD);
    } else {
        ensure!(!admin.join(MARKER).try_exists()?, HOLD);
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static INTERRUPT_CREATING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Record {
    fn save(&mut self, dir: &Path, phase: Phase, step: &str) -> Result<()> {
        self.phase = phase;
        if self.progress.last().is_none_or(|s| s != step) {
            if self.progress.len() >= 32 {
                self.progress.remove(0);
            }
            self.progress.push(step.to_owned());
        }
        crate::config::atomic_write_mode(
            &dir.join("record"),
            &serde_json::to_vec(self)?,
            Some(0o600),
        )
    }

    fn guard(
        &self,
        store: &Store,
        manifest: &SnapshotManifest,
        scratch: &Path,
    ) -> Result<(Owner, git::Git)> {
        self.inspect_source(store, manifest, scratch, false)
    }

    fn inspect_source(
        &self,
        store: &Store,
        manifest: &SnapshotManifest,
        scratch: &Path,
        preview: bool,
    ) -> Result<(Owner, git::Git)> {
        store.require_execution_unheld("local review commit")?;
        if let Some(identity) = &self.scratch_identity {
            ensure!(identity == &scratch_identity(scratch)?, HOLD);
        }
        let owner = {
            let reader = store.independent_reader()?;
            let db = reader.lock()?;
            super::require_local_write(&db, &self.attempt)?;
            let chat_hold =
                crate::chat::project_hold("(SELECT project_id FROM tasks WHERE id=a.task_id)");
            ensure!(db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM local_review_rounds r
                JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='capturing'
                JOIN attempts a ON a.id=f.attempt_id AND a.id=r.attempt_id
                JOIN claims c ON c.attempt_id=a.id AND c.state='running'
                JOIN task_branch_owners o ON o.attempt_id=a.id AND o.state='owned'
                JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.state='ready'
                  AND c.task_id=a.task_id AND o.task_id=a.task_id AND c.repository_identity=w.repository_identity
                  AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
                WHERE r.freeze_id=?1 AND r.attempt_id=?2 AND r.proof=?3 AND r.snapshot_id IS NULL
                 AND f.kind='candidate' AND r.parent=?5
                 AND ((a.status='running' AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.id=a.task_id
                      AND t.attention IN ('paused','pause_requested','restart_parked','resume_failed')))
                      OR (a.status='held' AND ?7)) AND a.base_revision=?4 AND o.head IN (?5,?6)
                 AND (?9 OR (r.resume_id IS ?8 AND (r.resume_id IS NULL OR r.resume_version=(SELECT version FROM tasks WHERE id=a.task_id))))
                 AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
                    AND state NOT IN ('rejected','finished','cancelled','superseded'))
                 AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=a.id)
                 AND NOT EXISTS(SELECT 1 FROM check_runs k WHERE k.attempt_id=a.id
                     AND k.status IN ('launch_reserved','running','recovery_required','launch_ambiguous'))
                 AND NOT {chat_hold}
                 AND NOT EXISTS(SELECT 1 FROM chat_blocked_attempts b WHERE b.attempt_id=a.id)
                 AND EXISTS(SELECT 1 FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id
                   JOIN role_results rr ON rr.session_id=s.id AND rr.role_generation_id=g.id AND rr.consumed_at IS NULL
                   WHERE g.id=f.source_role_generation_id AND g.attempt_id=a.id AND s.status='exited' AND g.status='exited'
                     AND json_extract(s.exit_json,'$.process_group_quiescent')=1
                     AND ((a.phase='implementation' AND rr.outcome='candidate_ready' AND g.role='implementer')
                       OR (a.phase='result_submitted' AND EXISTS(SELECT 1 FROM workflow_result_bindings b
                         WHERE b.attempt_id=a.id AND b.role_result_id=rr.id AND b.state='pending_quiescence')))))"),
                params![self.freeze,self.attempt,self.binding,manifest.original_base,self.parent,self.commit,
                    !preview && (self.phase==Phase::Captured || self.commit==self.parent),self.operation,preview],
                |r| r.get::<_,bool>(0))?,HOLD);
            ensure!(
                !db.query_row(crate::review::ACTIVE_WRITER_SQL, [&self.attempt], |r| r
                    .get::<_, bool>(0))?,
                HOLD
            );
            let owner = Owner::for_round(&db, &self.attempt, Some(&self.commit))?;
            if owner.head == self.parent
                || !matches!(self.phase, Phase::Promoting | Phase::Promoted)
            {
                ensure!(
                    crate::workflow::task_access::can_advance_in(
                        &db,
                        &store.compatibility_bundles,
                        &self.attempt
                    )?,
                    "Check task access before continuing."
                );
            }
            ensure!(
                self.source_key == source_key(&db, &self.attempt, &self.freeze)?
                    && self.binding
                        == json_hash(&(
                            &self.freeze,
                            &self.attempt,
                            &self.draft,
                            &owner.proof,
                            &self.before,
                            &self.parent,
                            &self.policy,
                            &self.subject,
                            &self.source_key,
                            &self.original_index,
                            self.index_matches_base
                        ))?
                    && reservation::commit_key(&db, &owner.task)? == self.policy,
                HOLD
            );
            reservation::require_source(&db, &owner.task, &manifest.original_base)?;
            check_marker(&db, &self.attempt, &owner.admin)?;
            owner
        };
        if owner.head == self.parent {
            ensure!(self.after.is_none() && self.phase != Phase::Promoted, HOLD);
            owner.verify()?;
            ensure!(
                owner.attachment()? == self.before
                    && publication::Index::original_key(&owner.admin)? == self.original_index,
                HOLD
            );
        } else {
            owner.check_attachment(&self.before, self.after.as_deref())?;
            ensure!(
                owner.head == self.commit
                    && (self.phase == Phase::Promoting
                        || self.after.as_ref() == Some(&owner.attachment()?)),
                HOLD
            );
        }
        let git = git::Git::inspect(&owner.repo, scratch.parent().context(HOLD)?, None)?;
        ensure!(
            Policy::inspect(&git)?.key()? == self.policy,
            "Restore the reviewed Git identity and hooks before retrying."
        );
        let mut expected = manifest.clone();
        expected.candidate_head.clone_from(&owner.head);
        expected.snapshot_base.clone_from(&owner.head);
        ensure!(
            snapshot::verify_materialized(&expected, &owner.repo.root)?,
            "Task files changed after capture. Restore the captured files before retrying."
        );
        Ok((owner, git))
    }

    fn run_hook(
        &mut self,
        store: &Store,
        dir: &Path,
        git: &git::Git,
        root: &Path,
        name: &str,
    ) -> Result<()> {
        let command = runners::hook(git, root, &self.files, name)?;
        self.save(dir, Phase::HookStarted, &format!("Started {name}"))?;
        let attempt = self.attempt.clone();
        let allowed = || {
            store.lock().and_then(|db|Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM attempts a
            JOIN tasks t ON t.id=a.task_id WHERE a.id=?1 AND a.status='running'
              AND t.attention NOT IN ('paused','pause_requested','restart_parked','resume_failed')
              AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=a.id)
              AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
                    AND state NOT IN ('rejected','finished','cancelled','superseded')))",
            [&attempt],|r|r.get::<_,bool>(0))?)).unwrap_or(false)
        };
        let ok = runners::run_while(command, Duration::from_secs(30), allowed, |pid| {
            self.session = Some(pid);
            self.save(dir, Phase::HookStarted, &format!("Started {name}"))
        })?;
        self.session = None;
        if !ok {
            self.save(
                dir,
                if name == "post-commit" {
                    Phase::PostFailed
                } else {
                    Phase::Refused
                },
                &format!("{name} failed"),
            )?;
            bail!("A local hook failed. Check the review commit details.");
        }
        self.hooks_done.push(name.to_owned());
        self.save(
            dir,
            if name == "post-commit" {
                Phase::Indexed
            } else {
                Phase::Prepared
            },
            &format!("Finished {name}"),
        )
    }

    fn pristine(
        &self,
        git: &git::Git,
        root: &Path,
        post: bool,
        manifest: &SnapshotManifest,
    ) -> Result<()> {
        ensure!(
            git.tree(root)? == self.tree
                && regular(&root.join(".git/COMMIT_EDITMSG"), 4096)?
                    == format!("{}\n", self.subject).as_bytes(),
            "A hook changed the review message or staged files."
        );
        git.run(
            root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--exit-code",
                "--",
            ],
        )?;
        let expected = if post { &self.commit } else { &self.parent };
        ensure!(
            std::str::from_utf8(&git.run(root, &["rev-parse", "HEAD"])?)?.trim() == expected,
            HOLD
        );
        for (name, bytes) in &git.hooks {
            ensure!(
                regular(&root.join(".git/hooks").join(name), 65536)? == *bytes,
                HOLD
            );
        }
        for entry in &manifest.entries {
            ensure!(
                snapshot::entry_matches_path(entry, root)?,
                "A hook edited the private proposal."
            );
        }
        Ok(())
    }

    fn execute(
        &mut self,
        store: &Store,
        manifest: &SnapshotManifest,
        source: &Path,
        dir: &Path,
        scratch: &Path,
    ) -> Result<()> {
        let (owner, git) = self.guard(store, manifest, scratch)?;
        let reader = store.independent_reader()?;
        if self.phase != Phase::Captured {
            self.check_saved(manifest, source, &owner.repo.root)?;
        }
        let root = &scratch.join("tree");
        let admin = &owner.admin;
        if self.phase == Phase::Captured {
            let excluded = setup::exclusions(&*reader.lock()?, &self.attempt)?;
            let mut names = BTreeSet::new();
            let mut paths = Vec::new();
            for e in &manifest.entries {
                ensure!(
                    safe_path(&e.path)
                        && (e.deleted
                            || (e.kind == "file" && (e.mode & 0o111 == 0 || e.mode & 0o100 != 0)))
                        && names.insert(e.path.to_ascii_lowercase())
                        && names.len() <= 8192
                        && !excluded
                            .paths
                            .iter()
                            .any(|v| v.eq_ignore_ascii_case(&e.path)),
                    "Review contains an unsafe path, alias or link."
                );
                paths.push(e.path.as_str());
            }
            journal::directory(scratch)?;
            let mut cleanup = Scratch(scratch.to_owned());
            journal::directory(&scratch.join("home"))?;
            journal::directory(root)?;
            git.base(&owner.repo, root, &paths, &excluded, false)?;
            self.scratch_identity = Some(scratch_identity(scratch)?);
            snapshot::copy_verified_files(manifest, &self.draft, source, Some(root))?;
            git.run(root, &["add", "--force", "--all"])?;
            self.tree = git.tree(root)?;
            git.verify_tree(root, &self.tree, manifest)?;
            git.check_staged(root, &admin.join("index"), &self.tree)?;
            let edits = git.run(
                root,
                &[
                    "diff",
                    "--cached",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--name-only",
                    "-z",
                    "HEAD",
                    "--",
                ],
            )?;
            for path in std::str::from_utf8(&edits)?.split_terminator('\0') {
                ensure!(
                    self.files.len() < snapshot::REVIEW_PATH_LIMIT
                        && !matches!(
                            path.to_ascii_lowercase().rsplit('/').next(),
                            Some(".gitattributes" | ".gitignore" | "setup.sh")
                        ),
                    "Review setup rules or split this change before continuing."
                );
                let after = manifest
                    .entries
                    .iter()
                    .find(|e| e.path == path)
                    .and_then(|e| e.hash.clone());
                self.files.push(ReviewFile {
                    path: path.into(),
                    before: None,
                    after,
                });
            }
            crate::config::atomic_write_mode(
                &root.join(".git/COMMIT_EDITMSG"),
                format!("{}\n", self.subject).as_bytes(),
                Some(0o600),
            )?;
            if self.files.is_empty() {
                ensure!(
                    workspace::index_matches_base(&owner.repo.root, &self.parent)?,
                    "Resolve the staged-only changes before using an unchanged task tree."
                );
                self.commit.clone_from(&self.parent);
                self.save(dir, Phase::Confirmed, "Reused unchanged local tree")?;
            } else {
                ensure!(
                    store.lock()?.query_row(
                        "SELECT status='running' FROM attempts WHERE id=?1",
                        [&self.attempt],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "Resume this task before committing changed files."
                );
                if !git.hooks.is_empty() {
                    let private = workspace::inspect_for_registration(root)?;
                    setup::delivery_inputs(&*reader.lock()?, &self.attempt, &private, true)?;
                    git.verify_inventory(root, &self.files, &excluded)?;
                }
                self.save(dir, Phase::Prepared, "Verified private candidate tree")?;
            }
            cleanup.0.clear();
        }
        ensure!(
            root.canonicalize()? == *root && scratch.canonicalize()? == scratch,
            HOLD
        );
        git.verify_tree(root, &self.tree, manifest)?;
        if matches!(self.phase, Phase::Prepared | Phase::Refused) {
            for name in &git::HOOKS[..3] {
                if !git.hooks.contains_key(*name) || self.hooks_done.iter().any(|h| h == *name) {
                    continue;
                }
                self.guard(store, manifest, scratch)?;
                self.pristine(&git, root, false, manifest)?;
                setup::delivery_inputs(
                    &*reader.lock()?,
                    &self.attempt,
                    &workspace::inspect_for_registration(root)?,
                    false,
                )?;
                let outcome = self.run_hook(store, dir, &git, root, name);
                if self.phase != Phase::HookStarted
                    && self.pristine(&git, root, false, manifest).is_err()
                {
                    self.save(dir, Phase::Edited, "Hook edits require review")?;
                    bail!(
                        "A hook changed the private proposal. Return to review before committing."
                    );
                }
                outcome?;
            }
            self.guard(store, manifest, scratch)?;
            self.pristine(&git, root, false, manifest)?;
            let time = chrono::Utc::now().timestamp();
            self.commit_time = Some(time);
            self.commit =
                git.expected_commit(root, &self.tree, &self.parent, &self.subject, time)?;
            self.save(dir, Phase::Creating, "Creating local commit object")?;
            #[cfg(test)]
            ensure!(
                !INTERRUPT_CREATING.replace(false),
                "Interrupted before commit creation"
            );
        }
        if self.phase == Phase::Creating {
            // This private object database began with exactly one commit.
            let list = git.run(
                root,
                &[
                    "cat-file",
                    "--batch-all-objects",
                    "--batch-check=%(objecttype) %(objectname)",
                ],
            )?;
            let mut commits = std::str::from_utf8(&list)?
                .lines()
                .filter_map(|s| s.strip_prefix("commit "))
                .filter(|s| *s != self.parent);
            let time = self.commit_time.context(HOLD)?;
            ensure!(
                self.commit
                    == git.expected_commit(root, &self.tree, &self.parent, &self.subject, time)?,
                HOLD
            );
            if let Some(found) = commits.next() {
                ensure!(found == self.commit, HOLD);
            } else {
                // Even a late completion can only produce this same content-addressed object.
                self.guard(store, manifest, scratch)?;
                self.pristine(&git, root, false, manifest)?;
                ensure!(
                    self.commit
                        == git.commit(root, &self.tree, &self.parent, &self.subject, time)?,
                    HOLD
                );
            }
            ensure!(commits.next().is_none(), HOLD);
            git.verify_commit(root, &self.commit, &self.tree, &self.parent, &self.subject)?;
            self.save(dir, Phase::Created, "Verified local commit object")?;
        }
        if self.commit != self.parent {
            git.verify_commit(root, &self.commit, &self.tree, &self.parent, &self.subject)?;
        }
        let _write = snapshot::comparison::delivery::repository_lock(&owner.repo.common_directory)?;
        super::require_local_write(&*reader.lock()?, &self.attempt)?;
        if matches!(self.phase, Phase::Created | Phase::Importing) {
            let (live, _) = self.guard(store, manifest, scratch)?;
            ensure!(live.head == self.parent, HOLD);
            self.pristine(&git, root, false, manifest)?;
            self.save(dir, Phase::Importing, "Importing verified local objects")?;
            git.import(root, &live.repo, &self.tree, &self.commit)?;
            git.verify_local(&live.repo, root, &self.commit, &self.tree, &self.parent)?;
            self.index = Some(publication::Index::for_round(
                admin,
                root,
                dir,
                &self.original_index,
            )?);
            self.save(dir, Phase::Locking, "Reserving task index")?;
        }
        if self.phase == Phase::Locking {
            self.guard(store, manifest, scratch)?;
            if dir.join("index-next").try_exists()? {
                snapshot::comparison::delivery::move_index(dir, "index-next", admin, "index.lock")?;
            }
            self.index.as_ref().context(HOLD)?.pending(admin, dir)?;
            self.save(dir, Phase::Promoting, "Updating owned task branch")?;
        }
        if self.phase == Phase::Promoting {
            self.index.as_ref().context(HOLD)?.pending(admin, dir)?;
            let (live, _) = self.guard(store, manifest, scratch)?;
            git.verify_local(&live.repo, root, &self.commit, &self.tree, &self.parent)?;
            if live.head == self.parent {
                setup::require_ready(&*reader.lock()?, &self.attempt)?;
                git.publish_ref(root, &live.repo, &live.name, &self.commit, &self.parent)?;
            }
            let (live, _) = self.guard(store, manifest, scratch)?;
            ensure!(live.head == self.commit, HOLD);
            self.after = Some(live.attachment()?);
            self.save(dir, Phase::Promoted, "Confirmed task branch update")?;
        }
        if self.phase == Phase::Promoted {
            let (live, _) = self.guard(store, manifest, scratch)?;
            ensure!(live.head == self.commit, HOLD);
            live.advance_attachment(&self.before, self.after.as_deref().context(HOLD)?)?;
            {
                let db = store.lock()?;
                ensure!(db.execute("UPDATE task_branch_owners SET head=?1
                    WHERE attempt_id=?2 AND state='owned' AND head IN (?1,?3)
                      AND EXISTS(SELECT 1 FROM local_review_rounds WHERE freeze_id=?4 AND proof=?5 AND snapshot_id IS NULL)",
                    params![self.commit,self.attempt,self.parent,self.freeze,self.binding])?==1,HOLD);
                drop(db);
                ensure!(
                    crate::workflow::task_access::can_advance_in(
                        &*reader.lock()?,
                        &store.compatibility_bundles,
                        &self.attempt
                    )?,
                    HOLD
                );
            }
            self.index.as_ref().context(HOLD)?.finish(admin, dir, |_| {
                let (current, _) = self.guard(store, manifest, scratch)?;
                ensure!(
                    current.head == self.commit
                        && crate::workflow::task_access::can_advance_in(
                            &*reader.lock()?,
                            &store.compatibility_bundles,
                            &self.attempt
                        )?,
                    HOLD
                );
                current.verify()
            })?;
            self.save(dir, Phase::Indexed, "Confirmed task index")?;
        }
        if self.phase == Phase::Indexed {
            self.index.as_ref().context(HOLD)?.pending(admin, dir)?;
            if git.hooks.contains_key("post-commit")
                && !self.hooks_done.iter().any(|h| h == "post-commit")
            {
                let (current, _) = self.guard(store, manifest, scratch)?;
                ensure!(current.head == self.commit, HOLD);
                git.verify_local(&current.repo, root, &self.commit, &self.tree, &self.parent)?;
                git.run(root, &["update-ref", "HEAD", &self.commit])?;
                self.pristine(&git, root, true, manifest)?;
                setup::delivery_inputs(
                    &*reader.lock()?,
                    &self.attempt,
                    &workspace::inspect_for_registration(root)?,
                    false,
                )?;
                self.run_hook(store, dir, &git, root, "post-commit")?;
            }
            if self.hooks_done.iter().any(|h| h == "post-commit")
                && self.pristine(&git, root, true, manifest).is_err()
            {
                self.save(
                    dir,
                    Phase::PostFailed,
                    "Post-commit changed the private copy",
                )?;
                bail!("Post-commit changed the private copy. Inspect the local result before continuing.");
            }
            self.save(dir, Phase::Confirmed, "Local commit verified")?;
        }
        ensure!(self.phase == Phase::Confirmed, HOLD);
        let (live, _) = self.guard(store, manifest, scratch)?;
        ensure!(live.head == self.commit, HOLD);
        live.verify()?;
        setup::require_ready(&*reader.lock()?, &self.attempt)?;
        if let Some(index) = &self.index {
            index.pending(admin, dir)?;
            git.verify_local(&live.repo, root, &self.commit, &self.tree, &self.parent)?;
        }
        ensure!(
            workspace::index_matches_base(&live.repo.root, &self.commit)?,
            HOLD
        );
        Ok(())
    }
}

fn admin_for(db: &Connection, attempt: &str) -> Result<PathBuf> {
    generation(db, attempt, false)?;
    let root: String = db.query_row(
        "SELECT path FROM workspaces WHERE attempt_id=?1",
        [attempt],
        |r| r.get(0),
    )?;
    let data = regular(&Path::new(&root).join(".git"), 4096)?;
    Ok(PathBuf::from(
        std::str::from_utf8(&data)?
            .trim_end()
            .strip_prefix("gitdir: ")
            .context(HOLD)?,
    ))
}

pub(crate) fn draft(db: &Connection, freeze: &str) -> Result<Option<(String, SnapshotManifest)>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT draft_id,draft_json FROM local_review_rounds
        WHERE freeze_id=?1 AND snapshot_id IS NULL",
            [freeze],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(id, data)| Ok((id, serde_json::from_str(&data)?)))
        .transpose()
}

pub(crate) fn seal(
    store: &Store,
    attempt: &str,
    freeze: &str,
    id: &str,
    manifest: &mut SnapshotManifest,
    source: &Path,
    resume: Option<&str>,
) -> Result<()> {
    if !workspace::branch::managed(&*store.lock()?, attempt)? {
        return Ok(());
    }
    ensure!(
        Uuid::parse_str(id)?.to_string() == id
            && source.file_name().and_then(|v| v.to_str()) == Some(id)
            && fs::symlink_metadata(source)?.is_dir(),
        HOLD
    );
    let artifacts = source
        .parent()
        .and_then(Path::parent)
        .context(HOLD)?
        .canonicalize()?;
    let scratch = artifacts.join(format!("review-{}", Uuid::parse_str(freeze)?));
    let hash = digest(&serde_json::to_vec(manifest)?);
    let admin = admin_for(&*store.lock()?, attempt)?;
    let _lock = acquire(&admin)?;
    if draft(&*store.lock()?, freeze)?.is_none() {
        let (owner, key) = {
            let reader = store.independent_reader()?;
            let db = reader.lock()?;
            let owner = Owner::for_round(&db, attempt, None)?;
            owner.verify()?;
            check_marker(&db, attempt, &owner.admin)?;
            let key = reservation::commit_key(&db, &owner.task)?;
            (owner, key)
        };
        ensure!(
            owner.head == manifest.candidate_head && owner.admin == admin,
            HOLD
        );
        snapshot::verify_saved(manifest, &hash, source, None)?;
        snapshot::comparison::require_review_bounds(manifest)?;
        let before = owner.attachment()?;
        let source_key = source_key(&*store.lock()?, attempt, freeze)?;
        let original_index = publication::Index::original_key(&admin)?;
        let index_matches_base =
            workspace::index_matches_base(&owner.repo.root, &manifest.original_base)?;
        let binding = json_hash(&(
            freeze,
            attempt,
            &hash,
            &owner.proof,
            &before,
            &owner.head,
            &key,
            SUBJECT,
            &source_key,
            &original_index,
            index_matches_base,
        ))?;
        let mut record = Record {
            freeze: freeze.into(),
            attempt: attempt.into(),
            draft: hash.clone(),
            source_key,
            original_index,
            index_matches_base,
            canonical: None,
            binding,
            before,
            after: None,
            parent: owner.head,
            tree: String::new(),
            commit: String::new(),
            subject: SUBJECT.into(),
            policy: key,
            files: vec![],
            index: None,
            phase: Phase::Captured,
            hooks_done: vec![],
            progress: vec![],
            session: None,
            operation: None,
            scratch_identity: None,
            commit_time: None,
        };
        let dir = admin.join(format!("agentpane-review-{freeze}"));
        journal::directory(&dir)?;
        record.save(&dir, Phase::Captured, "Captured provisional task files")?;
        ensure!(store.lock()?.execute("INSERT INTO local_review_rounds(freeze_id,attempt_id,draft_id,draft_json,parent,proof)
            SELECT f.id,f.attempt_id,?3,?4,?5,?6 FROM freeze_intents f JOIN task_branch_owners o ON o.attempt_id=f.attempt_id
            WHERE f.id=?1 AND f.attempt_id=?2 AND f.state='capturing' AND f.kind='candidate'
              AND o.state='owned' AND o.head=?5 AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=f.attempt_id)",
            params![freeze,attempt,id,serde_json::to_string(manifest)?,record.parent,record.binding])?==1,HOLD);
        crate::config::atomic_write_mode(&admin.join(MARKER), freeze.as_bytes(), Some(0o600))?;
    }
    let mut record = load(&admin, freeze)?;
    ensure!(record.draft == hash && record.attempt == attempt, HOLD);
    let dir = directory(&admin, freeze)?;
    let operation: Option<String> = store.lock()?.query_row(
        "SELECT resume_id FROM local_review_rounds WHERE freeze_id=?1",
        [freeze],
        |r| r.get(0),
    )?;
    ensure!(operation.as_deref() == resume, HOLD);
    if operation.is_some() {
        ensure!(
            operation != record.operation,
            "This retry was already recorded. Refresh the task."
        );
        record.operation = operation;
        record.save(&dir, record.phase, "Retry authorized for this proposal")?;
    }
    record.execute(store, manifest, source, &dir, &scratch)?;
    let reader = store.independent_reader()?;
    let owner = Owner::for_round(&*reader.lock()?, attempt, Some(&record.commit))?;
    owner.verify()?;
    ensure!(owner.head == record.commit, HOLD);
    snapshot::canonical_head(manifest, &owner.repo.root, &record.commit)?;
    let canonical = snapshot::write_manifest(manifest, source)?;
    snapshot::verify_saved(manifest, &canonical, source, None)?;
    ensure!(
        snapshot::verify_materialized(manifest, &owner.repo.root)?,
        HOLD
    );
    ensure!(
        record
            .canonical
            .as_ref()
            .is_none_or(|saved| saved == &canonical),
        HOLD
    );
    record.canonical = Some(canonical);
    record.save(&dir, Phase::Confirmed, "Verified canonical review snapshot")?;
    let mut db = store.lock()?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM task_branch_owners WHERE head=?1 AND attempt_id=?2 AND state='owned'
        AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=?2))",params![record.commit,attempt],|r|r.get::<_,bool>(0))?,HOLD);
    ensure!(
        tx.execute(
            "UPDATE local_review_rounds SET tree=?1,commit_oid=?2,subject=?3,changed=parent<>?2
        WHERE freeze_id=?4 AND proof=?5 AND snapshot_id IS NULL",
            params![
                record.tree,
                record.commit,
                record.subject,
                freeze,
                record.binding
            ]
        )? == 1,
        HOLD
    );
    tx.commit()?;
    Ok(())
}

pub(crate) fn complete(
    db: &Connection,
    attempt: &str,
    freeze: &str,
    snapshot: &str,
    hash: &str,
) -> Result<Option<bool>> {
    if !workspace::branch::managed(db, attempt)? {
        return Ok(None);
    }
    let record = load(&admin_for(db, attempt)?, freeze)?;
    ensure!(
        record.phase == Phase::Confirmed
            && record.canonical.as_deref() == Some(hash)
            && record.source_key == source_key(db, attempt, freeze)?,
        HOLD
    );
    ensure!(db.execute("UPDATE local_review_rounds SET snapshot_id=?1,candidate_hash=?2
        WHERE freeze_id=?3 AND attempt_id=?4 AND snapshot_id IS NULL AND tree IS NOT NULL
        AND EXISTS(SELECT 1 FROM snapshots s JOIN task_branch_owners o ON o.attempt_id=s.attempt_id
          WHERE s.id=?1 AND s.kind='candidate' AND s.complete=1 AND o.attempt_id=?4 AND o.workspace_id=s.workspace_id
          AND o.state='owned' AND o.head=s.candidate_head AND o.head=local_review_rounds.commit_oid
          AND s.manifest_hash=?2 AND s.workspace_hash=?2)",
        params![snapshot,hash,freeze,attempt])?==1,HOLD);
    workspace::cleanup::remember_candidate(db, attempt, snapshot, &admin_for(db, attempt)?)?;
    Ok(Some(record.index_matches_base))
}

pub(crate) fn release_copy(
    store: &Store,
    attempt: &str,
    freeze: &str,
    snapshots: &Path,
) -> Result<()> {
    let admin = {
        let db = store.lock()?;
        if !workspace::branch::managed(&db, attempt)? {
            return Ok(());
        }
        admin_for(&db, attempt)?
    };
    let record = load(&admin, freeze)?;
    let dir = snapshots
        .parent()
        .context(HOLD)?
        .canonicalize()?
        .join(format!("review-{}", Uuid::parse_str(freeze)?));
    ensure!(
        record.phase == Phase::Confirmed
            && record.session.is_none()
            && record.scratch_identity.as_ref() == Some(&scratch_identity(&dir)?),
        HOLD
    );
    fs::remove_dir_all(dir)?;
    Ok(())
}

pub(crate) fn unfinished(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM local_review_rounds r JOIN freeze_intents f ON f.id=r.freeze_id
        WHERE r.attempt_id=?1 AND r.snapshot_id IS NULL AND f.state!='ended')",
        [attempt],|r|r.get(0))?)
}

pub(crate) fn check_end(db: &Connection, task: &str) -> Result<()> {
    let owned: Option<String> = db
        .query_row(
            "SELECT attempt_id FROM task_branch_owners
        WHERE task_id=?1 AND state='owned'",
            [task],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(attempt) = owned {
        workspace::branch::verify(db, &attempt)
            .context("Verify the owned task branch before retrying End.")?;
    }
    Ok(())
}

// End has already fenced this task. Never abandon a possible hook or an index/ref update.
pub(crate) fn end_capture(db: &Connection, task: &str, now: &str) -> Result<()> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT r.attempt_id,r.freeze_id FROM local_review_rounds r
        JOIN task_end_attempts e ON e.attempt_id=r.attempt_id AND e.phase='stopping'
        JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='capturing'
        WHERE e.task_id=?1 AND r.snapshot_id IS NULL",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((attempt, freeze)) = row {
        let admin = admin_for(db, &attempt)?;
        let _lock = acquire(&admin)?;
        check_marker(db, &attempt, &admin)?;
        let record = load(&admin, &freeze)?;
        ensure!(
            record.session.is_none()
                && matches!(
                    record.phase,
                    Phase::Captured
                        | Phase::Prepared
                        | Phase::Refused
                        | Phase::Edited
                        | Phase::Created
                        | Phase::Indexed
                        | Phase::PostFailed
                        | Phase::Confirmed
                ),
            HOLD
        );
        ensure!(db.execute("UPDATE freeze_intents SET state='ended',updated_at=?2 WHERE id=?1 AND state='capturing'",
            params![freeze,now])?==1,HOLD);
    }
    Ok(())
}

pub(crate) fn require(db: &Connection, attempt: &str) -> Result<()> {
    if workspace::branch::managed(db, attempt)? {
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts a JOIN sealed_local_candidates s
            ON s.attempt_id=a.id AND s.candidate_hash=a.candidate_hash WHERE a.id=?1)",
                [attempt],
                |r| r.get::<_, bool>(0)
            )?,
            "Finish the local review commit before using this candidate."
        );
        check_marker(db, attempt, &admin_for(db, attempt)?)?;
    }
    Ok(())
}

pub(crate) fn live(store: &Store, attempt: &str) -> Result<()> {
    if !workspace::branch::managed(&*store.lock()?, attempt)? {
        return Ok(());
    }
    let reader = store.independent_reader()?;
    let (path, raw, hash): (String, String, String) = {
        let db = reader.lock()?;
        ensure!(workspace::branch::managed(&db, attempt)?, HOLD);
        require(&db, attempt)?;
        setup::require_pinned_ready(&db, attempt)?;
        db.query_row(
            "SELECT w.path,s.manifest_json,s.manifest_hash FROM sealed_local_candidates c
            JOIN snapshots s ON s.id=c.snapshot_id JOIN workspaces w ON w.id=s.workspace_id
            JOIN attempts a ON a.id=c.attempt_id AND a.candidate_hash=c.candidate_hash
            WHERE a.id=?1",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    };
    let manifest: SnapshotManifest = serde_json::from_str(&raw)?;
    ensure!(
        digest(&serde_json::to_vec(&manifest)?) == hash
            && snapshot::verify_materialized(&manifest, Path::new(&path))?
            && workspace::index_matches_base(Path::new(&path), &manifest.candidate_head)?,
        "The task files changed. Capture and review the new revision first."
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    task_id: String,
    expected_version: i64,
}

pub(crate) fn valid_resume(body: &Value) -> bool {
    body.as_object().is_some_and(|o| o.len() == 6)
        && body["action"] == "retry"
        && body["preview"].as_str().is_some_and(|key| {
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
}

fn pending(db: &Connection, task: &str, version: i64) -> Result<Option<Record>> {
    let row:Option<(String,String)>=db.query_row("SELECT r.attempt_id,r.freeze_id FROM local_review_rounds r
        JOIN task_branch_owners o ON o.attempt_id=r.attempt_id AND o.state='owned'
        JOIN tasks t ON t.id=o.task_id JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='capturing'
        WHERE t.id=?1 AND t.version=?2 AND r.snapshot_id IS NULL
          AND NOT EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=r.attempt_id)",
        params![task,version],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    row.map(|(attempt, freeze)| {
        let admin = admin_for(db, &attempt)?;
        check_marker(db, &attempt, &admin)?;
        load(&admin, &freeze)
    })
    .transpose()
}

impl Record {
    fn retry_key(&self, db: &Connection, task: &str, version: i64) -> Result<Option<String>> {
        if matches!(
            self.phase,
            Phase::Edited | Phase::HookStarted | Phase::PostFailed
        ) {
            return Ok(None);
        }
        let (prior,head): (Option<String>,String) = db.query_row(
            "SELECT r.resume_id,o.head FROM local_review_rounds r JOIN task_branch_owners o
              ON o.attempt_id=r.attempt_id AND o.state='owned' WHERE r.freeze_id=?1 AND r.snapshot_id IS NULL",
            [&self.freeze],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )?;
        Ok(Some(json_hash(&(
            task, version, "retry", self, prior, head,
        ))?))
    }

    fn check_saved(&self, draft: &SnapshotManifest, source: &Path, root: &Path) -> Result<()> {
        // Only the final manifest replacement may already have consumed the draft.
        if self.phase != Phase::Confirmed {
            return snapshot::verify_saved(draft, &self.draft, source, None);
        }
        if self.canonical.is_none()
            && snapshot::verify_saved(draft, &self.draft, source, None).is_ok()
        {
            return Ok(());
        }
        let mut sealed = draft.clone();
        snapshot::canonical_head(&mut sealed, root, &self.commit)?;
        let hash = digest(&serde_json::to_vec(&sealed)?);
        ensure!(
            self.canonical.as_ref().is_none_or(|value| value == &hash),
            HOLD
        );
        snapshot::verify_saved(&sealed, &hash, source, None)
    }

    fn verify_retry(&self, store: &Store, artifacts: &Path, recorded: &str) -> Result<()> {
        let (id, draft) = draft(&*store.lock()?, &self.freeze)?.context(HOLD)?;
        ensure!(
            digest(&serde_json::to_vec(&draft)?) == self.draft
                && draft.candidate_head == self.parent,
            HOLD
        );
        let scratch = artifacts
            .canonicalize()?
            .join(format!("review-{}", Uuid::parse_str(&self.freeze)?));
        let (owner, git) = self.inspect_source(store, &draft, &scratch, true)?;
        ensure!(Uuid::parse_str(&id)?.to_string() == id, HOLD);
        self.check_saved(
            &draft,
            &artifacts.join("snapshots").join(id),
            &owner.repo.root,
        )?;
        if owner.head == recorded {
            owner.verify()?;
            // Between the two index moves only the displaced and pending images exist.
            if self.phase != Phase::Promoted || owner.admin.join("index").try_exists()? {
                let reader = store.independent_reader()?;
                setup::require_ready(&*reader.lock()?, &self.attempt)?;
            }
        }
        if matches!(
            self.phase,
            Phase::Promoting | Phase::Promoted | Phase::Indexed | Phase::Confirmed
        ) && self.commit != self.parent
        {
            // A ref update can survive the transaction that records the new head.
            match self.phase {
                Phase::Promoting => ensure!(recorded == self.parent && self.after.is_none(), HOLD),
                Phase::Promoted => {
                    ensure!(recorded == self.parent || recorded == self.commit, HOLD)
                }
                _ => ensure!(recorded == self.commit && owner.head == self.commit, HOLD),
            }
            let dir = directory(&owner.admin, &self.freeze)?;
            self.index
                .as_ref()
                .context(HOLD)?
                .pending(&owner.admin, &dir)?;
            let root = scratch.join("tree");
            git.verify_tree(&root, &self.tree, &draft)?;
            git.verify_commit(&root, &self.commit, &self.tree, &self.parent, &self.subject)?;
            git.verify_local(&owner.repo, &root, &self.commit, &self.tree, &self.parent)?;
        } else {
            ensure!(owner.head == recorded, HOLD);
        }
        Ok(())
    }
}

fn running(db: &Connection, attempt: &str) -> Result<bool> {
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(admin_for(db, attempt)?.join("delivery.lock"))?;
    match fs2::FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(true),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn authorize(
    db: &Connection,
    task: &str,
    version: i64,
    preview: &str,
    action: &str,
    operation: &str,
) -> Result<()> {
    let record = pending(db, task, version)?.context(HOLD)?;
    ensure!(action=="retry" && !running(db,&record.attempt)? && record.retry_key(db,task,version)?.as_deref()==Some(preview) &&
        db.execute("UPDATE local_review_rounds SET resume_id=?1,resume_version=?3 WHERE freeze_id=?2 AND snapshot_id IS NULL",
        params![operation,record.freeze,version])?==1,"Refresh the local review commit before retrying.");
    Ok(())
}

pub(crate) fn read(store: &Store, artifacts: &Path, input: Query) -> Result<Value> {
    let task = &input.task_id;
    let version = input.expected_version;
    let db = store.lock()?;
    let current: Option<(String, String, String, String, bool)> = db
        .query_row(
            "SELECT o.attempt_id,o.branch,a.base_revision,o.head,o.state='retained'
        FROM task_branch_owners o JOIN attempts a ON a.id=o.attempt_id
        WHERE o.task_id=?1 AND (o.state='owned' OR (o.state='retained' AND EXISTS(
            SELECT 1 FROM task_ends e WHERE e.task_id=o.task_id AND e.phase='ended')))
        ORDER BY o.rowid DESC LIMIT 1",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    ensure!(
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND version=?2)",
            params![task, version],
            |r| r.get::<_, bool>(0)
        )?,
        "The task changed. Refresh its review details."
    );
    let mut view = json!({"task_id":task,"version":version,"branch":null,"base":null,"head":null,
        "state":"unavailable","reason":"This task has no confirmed separate task branch.",
        "rounds":[],"preview":null,"action":null,"files":[],"progress":[]});
    let Some((attempt, branch, base, head, ended)) = current else {
        return Ok(view);
    };
    let mut stmt=db.prepare("SELECT r.attempt_id,r.snapshot_id,r.candidate_hash,r.commit_oid,r.parent,r.tree,r.subject
        FROM local_review_rounds r JOIN task_branch_owners o ON o.attempt_id=r.attempt_id
        JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=r.attempt_id AND s.complete=1
          AND s.candidate_head=r.commit_oid AND s.manifest_hash=r.candidate_hash AND s.workspace_hash=r.candidate_hash
        WHERE o.task_id=?1 AND r.changed=1 ORDER BY r.rowid")?;
    let rows=stmt.query_map([task],|r|Ok(json!({"attempt_id":r.get::<_,String>(0)?,"snapshot_id":r.get::<_,String>(1)?,
        "candidate_hash":r.get::<_,String>(2)?,"commit":r.get::<_,String>(3)?,"parent":r.get::<_,String>(4)?,
        "tree":r.get::<_,String>(5)?,"subject":r.get::<_,String>(6)?})))?;
    let mut rounds = Vec::new();
    let mut bytes = 0usize;
    for row in rows {
        let row = row?;
        bytes = bytes
            .checked_add(serde_json::to_vec(&row)?.len() + 1)
            .context(HOLD)?;
        ensure!(
            bytes <= 12 * 1024 * 1024,
            "Review history exceeds the desktop reply limit."
        );
        rounds.push(row);
    }
    drop(stmt);
    view["branch"] = json!(branch);
    view["base"] = json!(base);
    let has_rounds = !rounds.is_empty();
    view["rounds"] = Value::Array(rounds);
    if let Some(reason) = db
        .query_row(
            "SELECT reason FROM workspace_cleanup WHERE task_id=?1 AND intent IS NOT NULL",
            [task],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        view["head"] = json!(head);
        view["state"] = json!("local");
        view["reason"] = json!(reason);
        return Ok(view);
    }
    let pending_record = match pending(&db, task, version) {
        Ok(record) => record,
        Err(_) => {
            view["state"] = json!("held");
            view["reason"] = json!(HOLD);
            return Ok(view);
        }
    };
    if ended {
        view["state"] = json!("local");
        view["reason"] =
            json!("Task ended. Recorded local rounds are available for inspection only.");
    } else if let Some(record) = pending_record {
        if running(&db, &attempt)? {
            view["state"] = json!("preparing");
            view["reason"] = json!("Preparing a local review commit. Refresh to check progress.");
            view["progress"] = json!(record.progress);
            return Ok(view);
        }
        let (state,reason)=match record.phase {
            Phase::Edited=>("review_changes","A hook edited the private proposal. A safe patch is unavailable. Use End and Start over, review the hook and capture a fresh result."),
            Phase::HookStarted=>("held","The local hook has no confirmed outcome. Preserve the worktree for inspection. It will not run again automatically."),
            Phase::PostFailed=>("held","The local commit and index were updated but post-commit failed or changed the private copy. Inspect the local result. The hook will not be repeated."),
            Phase::Refused=>("retry","A local hook refused the commit. Check its requirements before retrying."),
            Phase::Promoting|Phase::Promoted=>("retry","The local branch update needs reconciliation. The displayed head is the last recorded task head. Retry to check the branch and finish its index."),
            _=>("retry","A local review commit is pending. Retry to verify the recorded steps and finish this candidate."),
        };
        view["state"] = json!(state);
        view["reason"] = json!(reason);
        view["progress"] = json!(record.progress);
        view["files"] = json!(record
            .files
            .iter()
            .filter(|f| workspace::setup::safe_label(&f.path))
            .map(
                |f| json!({"path":f.path,"status":if f.after.is_some(){"changed"}else{"deleted"},
            "detail":"Private proposal. No hook output is displayed."})
            )
            .collect::<Vec<_>>());
        if let Some(key) = record.retry_key(&db, task, version)? {
            drop(db);
            if record.verify_retry(store, artifacts, &head).is_err() {
                view["state"] = json!("held");
                view["reason"]=json!("Check the original task worktree, branch, index and reviewed settings. Resume any paused task and refresh before retrying.");
                return Ok(view);
            }
            let db = store.lock()?;
            let current = pending(&db, task, version)?.context(HOLD)?;
            ensure!(
                !running(&db, &attempt)?
                    && current.retry_key(&db, task, version)?.as_ref() == Some(&key),
                HOLD
            );
            view["preview"] = json!(key);
            view["action"] = json!("retry");
            view["head"] = json!(head);
        } else if workspace::branch::verify(&db, &attempt).is_ok() {
            view["head"] = json!(head);
        }
    } else if unfinished(&db, &attempt)? || workspace::branch::verify(&db, &attempt).is_err() {
        view["state"] = json!("held");
        view["reason"] = json!(HOLD);
    } else {
        view["head"] = json!(head);
        if let Some(freeze) = db
            .query_row(
                "SELECT freeze_id FROM local_review_rounds WHERE attempt_id=?1
            AND snapshot_id IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                [&attempt],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            view["progress"] = json!(load(&admin_for(&db, &attempt)?, &freeze)?.progress);
        }
        view["state"] = json!(if has_rounds { "sealed" } else { "local" });
        view["reason"]=json!("Local only. An unchanged tree reuses its commit. Acceptance keeps this task's place until merge or End.");
    }
    Ok(view)
}

pub(crate) fn require_retry(
    store: &Store,
    artifacts: &Path,
    task: &str,
    version: i64,
    preview: &str,
) -> Result<()> {
    let view = read(
        store,
        artifacts,
        Query {
            task_id: task.into(),
            expected_version: version,
        },
    )?;
    ensure!(
        view["action"] == "retry" && view["preview"] == preview,
        HOLD
    );
    Ok(())
}

pub(super) fn published_source(
    db: &Connection,
    attempt: &str,
    freeze: &str,
    proof: &str,
    revision: (&str, &str, &str),
    hash: &str,
) -> Result<()> {
    let (parent, commit, tree) = revision;
    let admin = admin_for(db, attempt)?;
    let dir = directory(&admin, freeze)?;
    let r: Record = serde_json::from_slice(&regular(&dir.join("record"), 2 * 1024 * 1024)?)?;
    ensure!(
        r.freeze == freeze
            && r.attempt == attempt
            && r.phase == Phase::Confirmed
            && r.binding == proof
            && r.parent == parent
            && r.tree == tree
            && r.commit == commit
            && r.canonical.as_deref() == Some(hash)
            && r.subject == SUBJECT,
        HOLD
    );
    Ok(())
}
