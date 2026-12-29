use super::model::{Change, Checkpoint, Combination, Comparison, Method, Replay, Revision, Source};
use super::wire::Command;
use crate::config::InstancePaths;
use crate::delivery::{self, git, journal, oid, round, safe_path, Scratch};
use crate::snapshot::{self, SnapshotManifest};
use crate::store::{json_hash, Store};
use crate::workspace::{self, overlay::Input, reservation, setup::Exclusions, RepositoryInfo};
use anyhow::{ensure, Context, Result};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const SUBJECT: &str = "Record task changes for review";
const MOVED: &str = "The task or target branch changed. Refresh the comparison.";

struct Round {
    commit: String,
    tree: String,
    manifest: SnapshotManifest,
}

struct History {
    repo: RepositoryInfo,
    policy: String,
    selected: Option<Input>,
    baseline: Option<SnapshotManifest>,
    excluded: Exclusions,
    watched: BTreeSet<String>,
    rounds: Vec<Round>,
}

fn registered(
    db: &Connection,
    point: &Checkpoint,
    grant: Option<&Command>,
) -> Result<RepositoryInfo> {
    let s = &point.source;
    let (project, branch): (String, String) = db.query_row(
        "SELECT t.project_id,h.target_branch FROM target_source_heads h
         JOIN tasks t ON t.id=h.task_id WHERE h.attempt_id=?1",
        [&s.attempt_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let registration = delivery::repositories(db, &project)?;
    let owner = workspace::branch::Owner::for_round(db, &s.attempt_id, None)?;
    owner.verify()?;
    round::check_marker(db, &s.attempt_id, &owner.admin)?;
    let retained = if let Some(command) = grant {
        let tx = db.unchecked_transaction()?;
        let proposal = super::current(&tx, point)?.context(MOVED)?;
        super::retained_link(
            &tx,
            &proposal,
            &project,
            s,
            &point.target.branch,
            &point.target.local,
            Some(command),
        )?
    } else {
        super::retained_source(db, point)?
    };
    ensure!(
        retained
            && delivery::generation(db, &s.attempt_id, false)? == s.workspace_generation
            && owner.task == s.task_id
            && owner.name == s.branch
            && owner.head == s.head
            && owner.repo.common_directory == registration.repo.common_directory
            && registration.registration == point.target.registration
            && branch == point.target.branch
            && point.target.remote.as_ref().is_none_or(|remote| {
                registration.settings["reason"] == ""
                    && registration.settings["selected"] == remote.repository
            }),
        "Review the registered project, task workspace and current target again."
    );
    Ok(owner.repo)
}

fn history(
    db: &Connection,
    point: &Checkpoint,
    snapshots: &Path,
    grant: Option<&Command>,
) -> Result<History> {
    let repo = registered(db, point, grant)?;
    let s = &point.source;
    let selected = reservation::input(db, &s.task_id)?;
    ensure!(
        selected.as_ref().map(json_hash).transpose()? == point.selected_input_hash
            && selected
                .as_ref()
                .is_none_or(|input| input.valid() && input.commit == s.base),
        "Review the selected task inputs again."
    );
    let mut inputs = db.prepare(
        "SELECT i.key FROM task_workspace_plans p,json_each(p.review_json,'$.inputs') i
         WHERE p.task_id=?1",
    )?;
    let mut watched = super::policy_paths(db, s)?;
    for key in inputs.query_map([&s.task_id], |row| row.get::<_, String>(0))? {
        let key = key?;
        if let Some(path) = key.strip_prefix("working/") {
            watched.insert(path.to_owned());
        }
        watched.insert(key);
    }
    let sealed = sealed_candidate(db, s, snapshots)?;
    let baseline = if let Some(id) = &sealed.baseline_snapshot_id {
        ensure!(
            Uuid::parse_str(id)?.to_string() == *id,
            "Invalid selected input baseline."
        );
        let baseline = workspace::overlay::baseline(db, &s.task_id, id, &s.base)?;
        snapshot::verify_saved(&baseline, &json_hash(&baseline)?, &snapshots.join(id), None)?;
        Some(baseline)
    } else {
        None
    };
    ensure!(
        selected.is_some() == baseline.is_some(),
        "Missing selected input evidence."
    );
    let rounds = reviewed_rounds(db, s, &repo, &sealed, baseline.as_ref())?;
    Ok(History {
        repo,
        policy: reservation::commit_key(db, &s.task_id)?,
        selected,
        baseline,
        excluded: workspace::setup::exclusions(db, &s.attempt_id)?,
        watched,
        rounds,
    })
}

fn sealed_candidate(db: &Connection, s: &Source, snapshots: &Path) -> Result<SnapshotManifest> {
    let raw: String = db.query_row(
        "SELECT manifest_json FROM snapshots WHERE id=?1 AND attempt_id=?2 AND workspace_id=?3
         AND kind='candidate' AND complete=1 AND manifest_hash=?4 AND workspace_hash=?4
         AND original_base=?5 AND candidate_head=?6 AND snapshot_base=?6",
        [
            &s.snapshot_id,
            &s.attempt_id,
            &s.workspace_id,
            &s.candidate_hash,
            &s.base,
            &s.head,
        ],
        |row| row.get(0),
    )?;
    let sealed: SnapshotManifest = serde_json::from_str(&raw)?;
    ensure!(
        Uuid::parse_str(&s.snapshot_id)?.to_string() == s.snapshot_id
            && snapshots.canonicalize()? == snapshots
            && sealed.original_base == s.base
            && sealed.candidate_head == s.head,
        "The sealed candidate differs from the reviewed commits."
    );
    snapshot::verify_saved(
        &sealed,
        &s.candidate_hash,
        &snapshots.join(&s.snapshot_id),
        None,
    )?;
    Ok(sealed)
}

fn reviewed_rounds(
    db: &Connection,
    source: &Source,
    repo: &RepositoryInfo,
    sealed: &SnapshotManifest,
    baseline: Option<&SnapshotManifest>,
) -> Result<Vec<Round>> {
    let mut stmt = db.prepare(
        "WITH RECURSIVE lineage(id) AS (SELECT ?1 UNION SELECT o.parent FROM task_branch_owners o
           JOIN lineage l ON l.id=o.attempt_id WHERE o.task_id=?2 AND o.parent IS NOT NULL)
         SELECT r.attempt_id,r.freeze_id,r.proof,r.parent,r.commit_oid,r.tree,r.candidate_hash,s.manifest_json
         FROM local_review_rounds r JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=r.attempt_id
           AND s.complete=1 AND s.kind='candidate' AND s.manifest_hash=r.candidate_hash AND s.workspace_hash=r.candidate_hash
         JOIN freeze_intents f ON f.id=r.freeze_id AND f.result_snapshot_id=s.id AND f.state='complete'
         WHERE r.attempt_id IN lineage AND r.changed=1 ORDER BY r.rowid LIMIT 65",
    )?;
    let mut rows = stmt.query([&source.attempt_id, &source.task_id])?;
    let mut rounds = Vec::new();
    let mut expected = source.base.clone();
    while let Some(row) = rows.next()? {
        let get = |i: usize| row.get::<_, String>(i);
        let (parent, commit, tree, hash) = (get(3)?, get(4)?, get(5)?, get(6)?);
        ensure!(
            rounds.len() < 64 && parent == expected && oid(&commit) && oid(&tree),
            "Review the complete task history. Compare up to 64 changed rounds."
        );
        round::published_source(
            db,
            &get(0)?,
            &get(1)?,
            &get(2)?,
            (&parent, &commit, &tree),
            &hash,
        )?;
        let manifest: SnapshotManifest = serde_json::from_str(&get(7)?)?;
        ensure!(
            manifest.entries.len() <= 8192
                && manifest.original_base == source.base
                && manifest.candidate_head == commit
                && manifest.repository_identity == repo.identity
                && json_hash(&manifest)? == hash
                && manifest.baseline_snapshot_id == sealed.baseline_snapshot_id,
            "The saved task inventory changed."
        );
        if let Some(baseline) = baseline {
            ensure!(
                snapshot::task_changed_paths(baseline, &manifest)? == manifest.task_changed_paths,
                "Review the selected input and task attribution again."
            );
        }
        expected.clone_from(&commit);
        rounds.push(Round {
            commit,
            tree,
            manifest,
        });
    }
    let last = &rounds.last().context("Missing task history.")?.manifest;
    ensure!(
        expected == source.head
            && sealed.task_changed_paths == last.task_changed_paths
            && snapshot::task_changed_paths(last, sealed)?.is_empty(),
        "Incomplete task commit history."
    );
    Ok(rounds)
}

struct Private {
    scratch: Scratch,
    root: PathBuf,
    git: git::Git,
}

impl Private {
    fn new(storage: &Path, repo: &RepositoryInfo, fingerprint: &str) -> Result<Self> {
        ensure!(
            storage.canonicalize()? == storage && !storage.starts_with(&repo.root),
            "Review private comparison storage."
        );
        let dir = storage.join(format!("target-{}", Uuid::new_v4()));
        journal::directory(&dir)?;
        let scratch = Scratch(dir);
        let root = scratch.0.join("tree");
        journal::directory(&root)?;
        journal::directory(&scratch.0.join("home"))?;
        let git = git::Git::inspect(repo, &scratch.0, Some(fingerprint))?;
        git.run(
            &root,
            &["init", "-q", "--template=", "--initial-branch=preview"],
        )?;
        Ok(Self { scratch, root, git })
    }

    fn refs(&self, repo: &RepositoryInfo, point: &Checkpoint) -> Result<()> {
        for (branch, id) in [
            (&point.source.branch, &point.source.head),
            (&point.target.branch, &point.target.local),
        ] {
            let name = format!("refs/heads/{branch}");
            let bytes = git::output(
                self.git
                    .private_git(&self.root)?
                    .arg("--git-dir")
                    .arg(&repo.common_directory)
                    .args([
                        "-c",
                        "core.hooksPath=/dev/null",
                        "for-each-ref",
                        "--count=2",
                        "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)",
                        &name,
                    ]),
                &self.scratch.0,
                &[],
                4096,
            )?;
            ensure!(
                bytes == format!("{name}\0{id}\0commit\0\n").as_bytes(),
                MOVED
            );
        }
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.git.run(&self.root, args)
    }

    fn read_source(&self, objects: &Path, args: &[&str]) -> Result<Vec<u8>> {
        git::output(
            self.git
                .private_git(&self.root)?
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects)
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args),
            &self.scratch.0,
            &[],
            git::INVENTORY,
        )
    }

    fn load(&self, point: &Checkpoint, history: &History) -> Result<(PathBuf, BTreeSet<String>)> {
        let common = &history.repo.common_directory;
        let objects = common.join("objects");
        ensure!(
            objects.canonicalize()? == objects
                && !objects.as_os_str().as_encoded_bytes().contains(&b':')
                && !objects.join("info/alternates").try_exists()?
                && !common.join("info/grafts").try_exists()?
                && !common.join("shallow").try_exists()?,
            "Review the Git object store. A complete local history is required."
        );
        let s = &point.source;
        let target = &point.target.local;
        let start = history
            .selected
            .as_ref()
            .map_or(&s.base, |input| &input.parent);
        let bases = self
            .read_source(&objects, &["merge-base", "--all", &s.head, target])
            .context("The starting history is missing or unrelated. Review the task base.")?;
        ensure!(
            bases == format!("{start}\n").as_bytes() || bases == format!("{}\n", s.base).as_bytes(),
            "The target history changed or already includes task commits. Review the branch history."
        );
        let mut ids = BTreeSet::new();
        let mut watched = history.watched.clone();
        let mut paths = BTreeSet::new();
        let commits = [start, &s.base, target]
            .into_iter()
            .chain(history.rounds.iter().map(|r| &r.commit))
            .collect::<BTreeSet<_>>();
        for commit in &commits {
            let tree = self.read_source(&objects, &["rev-parse", &format!("{commit}^{{tree}}")])?;
            let tree = std::str::from_utf8(&tree)?.trim_end();
            ensure!(oid(tree), "Missing comparison tree.");
            ids.insert(tree.to_owned());
            ids.insert((*commit).clone());
            let rows = self.read_source(&objects, &["ls-tree", "-rltz", commit])?;
            watched.extend(inventory(&rows, history)?);
            for row in std::str::from_utf8(&rows)?.split_terminator('\0') {
                let (header, path) = row.split_once('\t').context("Missing tree entry.")?;
                let id = header
                    .split_whitespace()
                    .nth(2)
                    .context("Missing object.")?;
                ensure!(
                    oid(id) && ids.len() < 65536,
                    "Reduce the comparison history."
                );
                ids.insert(id.to_owned());
                paths.insert(path.to_owned());
                ensure!(
                    paths.len() <= 16384,
                    "Too many distinct paths in this comparison."
                );
            }
        }
        self.git.copy_objects(&self.root, &objects, &ids)?;
        let input = paths
            .into_iter()
            .map(|path| format!("{path}\0"))
            .collect::<String>();
        for commit in commits {
            self.run(&["read-tree", commit])?;
            self.attributes(input.as_bytes())?;
        }
        Ok((objects, watched))
    }

    fn attributes(&self, input: &[u8]) -> Result<()> {
        let attrs = git::output(
            self.git.private_git(&self.root)?.args([
                "check-attr",
                "--cached",
                "--all",
                "-z",
                "--stdin",
            ]),
            &self.scratch.0,
            input,
            git::INVENTORY,
        )?;
        reservation::require_safe_attributes(&attrs)?;
        ensure!(
            !attrs
                .split(|b| *b == 0)
                .skip(1)
                .step_by(3)
                .any(|key| key == b"merge"),
            "A custom merge attribute prevents a verified comparison."
        );
        Ok(())
    }

    fn changes(
        &self,
        from: &str,
        to: &str,
        moves: bool,
        excluded: &Exclusions,
    ) -> Result<Vec<Change>> {
        let bytes = self.run(&[
            "diff-tree",
            "--raw",
            "--no-abbrev",
            "--no-commit-id",
            "-r",
            "-z",
            "--no-ext-diff",
            "--no-textconv",
            if moves { "-M" } else { "--no-renames" },
            from,
            to,
            "--",
        ])?;
        let mut fields = std::str::from_utf8(&bytes)?.split_terminator('\0');
        let mut changes = Vec::new();
        while let Some(header) = fields.next() {
            let parts = header
                .strip_prefix(':')
                .context("Invalid change.")?
                .split_ascii_whitespace()
                .collect::<Vec<_>>();
            let [old, new, before, after, status] = parts.as_slice() else {
                anyhow::bail!("Incomplete Git change.");
            };
            let mut path = || -> Result<String> {
                let name = fields.next().context("Missing change path.")?;
                check_path(name, excluded)?;
                Ok(name.to_owned())
            };
            let previous_path = if status.starts_with('R') {
                Some(path()?)
            } else {
                ensure!(
                    matches!(*status, "A" | "M" | "D"),
                    "Unsupported Git change."
                );
                None
            };
            ensure!(
                changes.len() < snapshot::REVIEW_PATH_LIMIT,
                "Reduce the change to 256 paths."
            );
            changes.push(Change {
                path: path()?,
                previous_path,
                old_mode: (*old).into(),
                new_mode: (*new).into(),
                before: (*old != "000000").then(|| (*before).into()),
                after: (*new != "000000").then(|| (*after).into()),
            });
        }
        Ok(changes)
    }

    fn selected(&self, input: &Input, target: &str, excluded: &Exclusions) -> Result<()> {
        self.git.verify_commit(
            &self.root,
            &input.commit,
            &input.tree,
            &input.parent,
            round::INPUT_SUBJECT,
        )?;
        let changes = self.changes(&input.parent, &input.commit, false, excluded)?;
        ensure!(
            changes.len() == input.files.len(),
            "The selected edit list changed."
        );
        for file in &input.files {
            let path = &file.edit.path;
            let change = changes
                .iter()
                .find(|c| &c.path == path)
                .context("Missing selected edit.")?;
            let (mode, status, bytes) = if let Some(blob) = &change.after {
                let status = if change.before.is_some() {
                    "modified"
                } else {
                    "added"
                };
                let bytes = git::output(
                    self.git
                        .private_git(&self.root)?
                        .args(["cat-file", "blob", blob]),
                    &self.scratch.0,
                    &[],
                    snapshot::FILE_LIMIT + 1,
                )?;
                (Some(change.new_mode.as_str()), status, bytes)
            } else {
                (None, "deleted", Vec::new())
            };
            ensure!(
                file.mode.as_deref() == mode && file.status == status && file.bytes == bytes.len()
                    && file.digest == delivery::digest(if mode.is_some() { &bytes } else { b"absent" })
                    && self.same_version(&input.commit, target, path)?,
                "Commit every selected version, mode and deletion independently on the target and refresh."
            );
        }
        Ok(())
    }

    fn same_version(&self, from: &str, to: &str, path: &str) -> Result<bool> {
        Ok(self.run(&["ls-tree", "-z", from, "--", path])?
            == self.run(&["ls-tree", "-z", to, "--", path])?)
    }

    fn check_selected(&self, history: &History, reviewed: &str, tree: &str) -> Result<()> {
        if let Some(input) = &history.selected {
            for file in &input.files {
                ensure!(
                    self.same_version(reviewed, tree, &file.edit.path)?,
                    "The result would lose a task change to a selected input. Review the task again."
                );
            }
        }
        Ok(())
    }

    fn originals(&self, point: &Checkpoint, history: &History) -> Result<Vec<Revision>> {
        if let Some(input) = &history.selected {
            self.selected(input, &point.target.local, &history.excluded)?;
            let baseline = history
                .baseline
                .as_ref()
                .context("Missing input baseline.")?;
            self.git.verify_tree(&self.root, &input.tree, baseline)?;
        }
        let mut parent = &point.source.base;
        let mut revisions = Vec::new();
        for round in &history.rounds {
            self.git
                .verify_commit(&self.root, &round.commit, &round.tree, parent, SUBJECT)?;
            self.git
                .verify_tree(&self.root, &round.tree, &round.manifest)?;
            let changes = self.changes(parent, &round.commit, true, &history.excluded)?;
            ensure!(!changes.is_empty(), "The saved task commit has no changes.");
            revisions.push(Revision {
                parent: parent.clone(),
                commit: round.commit.clone(),
                tree: round.tree.clone(),
                changes,
            });
            parent = &round.commit;
        }
        Ok(revisions)
    }

    fn start(&self, target: &str) -> Result<()> {
        self.run(&["read-tree", "--empty"])?;
        self.run(&["checkout", "-q", "--detach", target])?;
        Ok(())
    }

    fn combine(
        &self,
        objects: &Path,
        parent: &str,
        args: &[&str],
        history: &History,
    ) -> Result<Combination> {
        let (success, _) = git::capture(
            self.git
                .private_merge(&self.root)?
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects)
                .args(args),
            &self.scratch.0,
            &[],
            git::INVENTORY,
        )?;
        if !success {
            let raw = self.run(&["ls-files", "-u", "-z"])?;
            let mut paths = BTreeSet::new();
            for row in std::str::from_utf8(&raw)?.split_terminator('\0') {
                let (_, path) = row.split_once('\t').context("Unknown conflict entry.")?;
                check_path(path, &history.excluded)?;
                paths.insert(path.to_owned());
                ensure!(
                    paths.len() <= snapshot::REVIEW_PATH_LIMIT,
                    "Too many conflicts to compare."
                );
            }
            ensure!(
                !paths.is_empty(),
                "Git could not combine these commits. Review the history and Git settings."
            );
            return Ok(Combination::Conflict {
                paths: paths.into_iter().collect(),
            });
        }
        let tree = self.git.tree(&self.root)?;
        let rows = self.run(&["ls-tree", "-rltz", &tree])?;
        inventory(&rows, history)?;
        let names = self.run(&["ls-files", "-z"])?;
        self.attributes(&names)?;
        let changes = self.changes(parent, &tree, true, &history.excluded)?;
        Ok(Combination::Clean { tree, changes })
    }
}

fn check_path(path: &str, excluded: &Exclusions) -> Result<()> {
    ensure!(
        safe_path(path) && !excluded.paths.iter().any(|p| p.eq_ignore_ascii_case(path)),
        "Review excluded files or unsupported paths before comparing."
    );
    excluded.check(path.as_bytes())
}

fn inventory(rows: &[u8], history: &History) -> Result<BTreeSet<String>> {
    let (inputs, _) = reservation::tree_inventory(rows, &history.watched)?;
    for row in std::str::from_utf8(rows)?.split_terminator('\0') {
        let (_, path) = row.split_once('\t').context("Invalid comparison path.")?;
        check_path(path, &history.excluded)?;
    }
    Ok(inputs.into_keys().collect())
}

fn prepared(
    paths: &InstancePaths,
    point: &Checkpoint,
    grant: Option<&Command>,
) -> Result<(Private, History)> {
    point.identity()?;
    ensure!(
        point.method == Method::Squash,
        "This target comparison supports squash only. Review the selected merge method."
    );
    let reader = Store::open_current_readonly(&paths.database)?;
    let history = history(
        &*reader.lock()?,
        point,
        &paths.artifacts.join("snapshots"),
        grant,
    )?;
    let private = Private::new(&paths.artifacts, &history.repo, &point.git_hash)?;
    ensure!(
        round::Policy::inspect(&private.git)?.key()? == history.policy,
        "Restore the reviewed Git identity and settings before comparing."
    );
    private.refs(&history.repo, point)?;
    Ok((private, history))
}

fn recheck(
    paths: &InstancePaths,
    point: &Checkpoint,
    private: &Private,
    grant: Option<&Command>,
) -> Result<()> {
    let reader = Store::open_current_readonly(&paths.database)?;
    let db = reader.lock()?;
    let repo = registered(&db, point, grant)?;
    workspace::setup::require_pinned_ready(&db, &point.source.attempt_id)?;
    drop(db);
    let git = git::Git::inspect(&repo, &private.scratch.0, Some(&point.git_hash))?;
    ensure!(
        round::Policy::inspect(&git)?.key()? == round::Policy::inspect(&private.git)?.key()?,
        "Git settings changed during comparison."
    );
    private.refs(&repo, point)
}

pub(super) fn changed_paths(changes: &[Change]) -> impl Iterator<Item = &String> {
    changes
        .iter()
        .flat_map(|change| change.previous_path.iter().chain([&change.path]))
}

fn comparison(private: &Private, point: &Checkpoint, history: &History) -> Result<Comparison> {
    let (objects, watched) = private.load(point, history)?;
    let original = private.originals(point, history)?;
    let source = &point.source;
    let target = &point.target.local;
    let task_changes = private.changes(&source.base, &source.head, true, &history.excluded)?;
    let target_changes = private.changes(&source.base, target, true, &history.excluded)?;
    let affected_inputs = changed_paths(&target_changes)
        .filter(|path| watched.contains(*path))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    private.start(target)?;
    let combined = private.combine(
        &objects,
        target,
        &[
            "merge",
            "--squash",
            "--no-commit",
            "--no-edit",
            "--no-stat",
            &source.head,
        ],
        history,
    )?;
    // An independent target commit can contain the selected addition while
    // Git sees no net task change after a later worker deletion.
    if let Combination::Clean { tree, .. } = &combined {
        private.check_selected(history, &source.head, tree)?;
    }
    ensure!(
        point.combined_tree.as_ref().is_none_or(|expected| {
            matches!(&combined, Combination::Clean { tree, .. } if tree == expected)
        }),
        "The proposed tree changed. Refresh the comparison."
    );
    Ok(Comparison {
        target_changes,
        task_changes,
        affected_inputs,
        original,
        combined,
    })
}

pub(crate) fn compare(paths: &InstancePaths, point: &Checkpoint) -> Result<Comparison> {
    let (private, history) = prepared(paths, point, None)?;
    let result = comparison(&private, point, &history)?;
    recheck(paths, point, &private, None)?;
    Ok(result)
}

impl Private {
    fn export(&self, tree: &str) -> Result<PathBuf> {
        ensure!(
            self.git.tree(&self.root)? == tree,
            "The private index changed."
        );
        let dir = self.scratch.0.join("files");
        journal::directory(&dir)?;
        let prefix = dir
            .to_str()
            .context("Unsupported comparison storage path.")?;
        self.run(&["checkout-index", "--all", &format!("--prefix={prefix}/")])?;
        Ok(dir)
    }
}

// The worker must keep this guard through process teardown. Only files() is a
// check working directory. The private index and object database stay separate.
pub(crate) struct Checkout {
    private: Private,
    files: PathBuf,
}

impl Checkout {
    pub(crate) fn files(&self) -> &Path {
        &self.files
    }

    pub(crate) fn repository(&self) -> &Path {
        &self.private.root
    }
}

pub(crate) fn checkout(
    paths: &InstancePaths,
    point: &Checkpoint,
    expected: &Comparison,
) -> Result<Checkout> {
    reproduce(paths, point, expected, None)?.context("Compare a clean tree first.")
}

pub(super) fn reproduce(
    paths: &InstancePaths,
    point: &Checkpoint,
    expected: &Comparison,
    grant: Option<&Command>,
) -> Result<Option<Checkout>> {
    let (private, history) = prepared(paths, point, grant)?;
    ensure!(
        comparison(&private, point, &history)? == *expected,
        "Refresh the changed comparison before verification."
    );
    let files = point
        .combined_tree
        .as_deref()
        .map(|tree| private.export(tree))
        .transpose()?;
    recheck(paths, point, &private, grant)?;
    Ok(files.map(|files| Checkout { private, files }))
}

pub(crate) struct Replayed {
    pub(crate) steps: Vec<Replay>,
    pub(crate) checkout: Option<Checkout>,
    pub(crate) repair: Option<Repair>,
    pub(crate) checkpoint_hash: String,
    pub(crate) tree: String,
    pub(crate) changes: Vec<Change>,
}

impl Replayed {
    fn material(&self) -> Result<&Checkout> {
        match (&self.checkout, &self.repair) {
            (Some(checkout), None) => Ok(checkout),
            (None, Some(repair)) => Ok(&repair.prefix),
            _ => anyhow::bail!("Missing or inconsistent replay material."),
        }
    }

    pub(super) fn verify_tree(&self, tree: &str, manifest: &SnapshotManifest) -> Result<()> {
        let private = &self.material()?.private;
        private.git.verify_tree(&private.root, tree, manifest)
    }
}

pub(crate) struct Repair {
    prefix: Checkout,
    // The conflicting revision is the last attempted step. These follow it.
    pub(crate) remaining: Vec<Revision>,
}

impl Repair {
    pub(crate) fn files(&self) -> &Path {
        self.prefix.files()
    }
}

pub(crate) fn replay(
    paths: &InstancePaths,
    point: &Checkpoint,
    expected: &Comparison,
) -> Result<Replayed> {
    let expected_tree = match &expected.combined {
        Combination::Clean { tree, .. } => Some(tree),
        Combination::Conflict { .. } => None,
    };
    ensure!(
        point.combined_tree.as_ref() == expected_tree,
        "Refresh the approved comparison before replay."
    );
    let (private, history) = prepared(paths, point, None)?;
    let result = replay_steps(private, point, &history, &expected.original)?;
    recheck(paths, point, &result.material()?.private, None)?;
    Ok(result)
}

fn replay_steps(
    private: Private,
    point: &Checkpoint,
    history: &History,
    approved: &[Revision],
) -> Result<Replayed> {
    let (objects, _) = private.load(point, history)?;
    let original = private.originals(point, history)?;
    ensure!(
        original == approved,
        "The approved task commit sequence changed."
    );
    let mut parent = point.target.local.clone();
    private.start(&parent)?;
    let mut steps = Vec::new();
    let mut pending = original.into_iter();
    for original in pending.by_ref() {
        let combined = private.combine(
            &objects,
            &parent,
            &["cherry-pick", "--no-commit", &original.commit],
            history,
        )?;
        match combined {
            Combination::Conflict { paths } => {
                steps.push(Replay {
                    original,
                    replacement: None,
                    conflicts: paths,
                });
                break;
            }
            Combination::Clean { tree, changes } => {
                private.check_selected(history, &original.commit, &tree)?;
                // Keep empty steps and the reviewed timestamp for a stable one-to-one map.
                let stamp = private.run(&["log", "-1", "--format=%ct", &original.commit])?;
                let time = std::str::from_utf8(&stamp)?.trim_end().parse()?;
                let commit = private
                    .git
                    .commit(&private.root, &tree, &parent, SUBJECT, time)?;
                let replacement = Revision {
                    parent,
                    commit,
                    tree,
                    changes,
                };
                parent = replacement.commit.clone();
                steps.push(Replay {
                    original,
                    replacement: Some(replacement),
                    conflicts: Vec::new(),
                });
            }
        }
    }
    let conflict = steps
        .last()
        .context("Missing replay steps.")?
        .replacement
        .is_none();
    if conflict {
        // Discard every staged part of the failed pick, including clean hunks.
        // The detached target is the prefix when the first pick fails.
        private.run(&["read-tree", "--reset", &parent])?;
    }
    let tree = private.git.tree(&private.root)?;
    ensure!(
        private.run(&["rev-parse", &format!("{parent}^{{tree}}")])?
            == format!("{tree}\n").as_bytes()
            && (conflict || point.combined_tree.as_ref().is_none_or(|id| id == &tree)),
        "The replay differs from the expected tree. Review the task changes again."
    );
    let changes = private.changes(&point.target.local, &tree, true, &history.excluded)?;
    let reviewed = steps
        .iter()
        .rev()
        .find(|step| step.replacement.is_some())
        .map_or(&point.source.base, |step| &step.original.commit);
    let approved_changes =
        private.changes(&point.source.base, reviewed, true, &history.excluded)?;
    check_removals(&approved_changes, &changes)?;
    let files = private.export(&tree)?;
    let guard = Checkout { private, files };
    let (checkout, repair) = if conflict {
        let repair = Repair {
            prefix: guard,
            remaining: pending.collect(),
        };
        (None, Some(repair))
    } else {
        (Some(guard), None)
    };
    Ok(Replayed {
        steps,
        checkout,
        repair,
        checkpoint_hash: point.identity()?,
        tree,
        changes,
    })
}

fn check_removals(approved: &[Change], replayed: &[Change]) -> Result<()> {
    fn removal(change: &Change) -> Option<(&str, &str, Option<&str>)> {
        let path = change
            .previous_path
            .as_ref()
            .or_else(|| change.after.is_none().then_some(&change.path))?;
        Some((path, &change.old_mode, change.before.as_deref()))
    }
    let allowed: BTreeSet<_> = approved.iter().filter_map(removal).collect();
    ensure!(
        replayed
            .iter()
            .filter_map(removal)
            .all(|old| allowed.contains(&old)),
        "Replay would remove a different target file. Review the deletion or move."
    );
    Ok(())
}

#[cfg(test)]
mod tests;
