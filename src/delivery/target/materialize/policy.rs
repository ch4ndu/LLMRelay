use super::{replay_path, Change, Proof, Session, SnapshotEntry, SnapshotManifest};
use crate::{delivery, snapshot, trip, workspace::reservation};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

#[cfg(test)]
mod tests;

const REVIEW: &str =
    "The TRIP files differ from the reviewed setup. Restore the approved files and retry setup.";
const MANIFEST: &str = ".agents/trip-explorer/manifest.json";

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Overlay(BTreeMap<String, Addition>);

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Addition {
    file: Proof,
    blob: String,
}

impl Addition {
    fn read(root: &Path, change: &Change, expected: &str, saved: &SnapshotEntry) -> Result<Self> {
        let addition = Self {
            file: Proof::read(&root.join(&change.path))?,
            blob: change.after.clone().context(REVIEW)?,
        };
        ensure!(
            saved.path == change.path
                && addition.file.hash == expected
                && addition.matches_entry(saved)
                && addition.matches(change),
            REVIEW
        );
        Ok(addition)
    }

    fn matches_entry(&self, entry: &SnapshotEntry) -> bool {
        !entry.deleted
            && entry.kind == "file"
            && entry.mode == self.file.mode
            && entry.hash.as_ref() == Some(&self.file.hash)
    }

    fn matches(&self, change: &Change) -> bool {
        let mode = if self.file.mode & 0o100 == 0 {
            "100644"
        } else {
            "100755"
        };
        replay_path(&change.path)
            && change.previous_path.is_none()
            && change.before.is_none()
            && change.old_mode == "000000"
            && change.after.as_ref() == Some(&self.blob)
            && change.new_mode == mode
    }
}

fn single_addition<'a>(change: &Change, history: impl Iterator<Item = &'a Change>) -> bool {
    history
        .filter(|step| {
            step.previous_path
                .iter()
                .chain([&step.path])
                .any(|path| path.eq_ignore_ascii_case(&change.path))
        })
        .eq([change])
}

impl Overlay {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn task_changes(&self, changes: &[Change]) -> Result<Vec<Change>> {
        let mut edits = Vec::new();
        let mut seen = BTreeSet::new();
        for change in changes {
            for path in change.previous_path.iter().chain([&change.path]) {
                ensure!(seen.insert(path.to_ascii_lowercase()), REVIEW);
            }
            if let Some(addition) = self.0.get(&change.path) {
                ensure!(addition.matches(change), REVIEW);
            } else {
                edits.push(change.clone());
            }
        }
        ensure!(edits.len() + self.0.len() == changes.len(), REVIEW);
        Ok(edits)
    }

    pub(super) fn verify_base(&self, session: &Session, manifest: &SnapshotManifest) -> Result<()> {
        let target = &session.request.point.target.local;
        if self.is_empty() {
            return session.replay.verify_tree(target, manifest);
        }
        // Only this comparison asks Git to prove absence. Both saved manifests and
        // the replay tree include the complete, already installed files.
        let mut base = manifest.clone();
        for (path, addition) in &self.0 {
            let entry = base
                .entries
                .iter_mut()
                .find(|e| e.path == *path)
                .context(REVIEW)?;
            ensure!(addition.matches_entry(entry), REVIEW);
            entry.deleted = true;
        }
        session.replay.verify_tree(target, &base)
    }
}

fn installed(root: &Path, hash: &str) -> Result<BTreeMap<String, String>> {
    let path = root.join(MANIFEST);
    ensure!(path.canonicalize()? == path, REVIEW);
    let bytes = delivery::regular(&path, snapshot::FILE_LIMIT)?;
    ensure!(delivery::digest(&bytes) == hash, REVIEW);
    let manifest: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest["version"] == trip::PACKAGE_VERSION
            && manifest["agentpane"]["workflow_id"] == trip::WORKFLOW_ID
            && manifest["agentpane"]["upstream_source_hash"] == trip::source_hash()
            && manifest["agentpane"]["overlay_hash"] == trip::overlay_hash(),
        REVIEW
    );
    let mut files = BTreeMap::from([(MANIFEST.to_owned(), hash.to_owned())]);
    for name in ["config", "adapters", "preflight"] {
        files.insert(
            format!(".agents/trip-explorer/{name}.json"),
            manifest[format!("{name}_sha256")]
                .as_str()
                .context(REVIEW)?
                .to_owned(),
        );
    }
    for (path, digest) in manifest["base"].as_object().context(REVIEW)? {
        let digest = digest.as_str().context(REVIEW)?;
        files.insert(
            format!(
                ".agents/trip-explorer/base/{}/{path}",
                trip::PACKAGE_VERSION
            ),
            digest.to_owned(),
        );
        if let Some(skill) = path.strip_prefix("skills/") {
            files.insert(format!(".agents/skills/{skill}"), digest.to_owned());
        }
    }
    for (path, digest) in manifest["bin"].as_object().context(REVIEW)? {
        files.insert(
            format!(".agents/trip-explorer/bin/{path}"),
            digest.as_str().context(REVIEW)?.to_owned(),
        );
    }
    Ok(files)
}

struct Setup {
    project: String,
    manifest: String,
    managed: bool,
    guides: BTreeSet<String>,
    package: BTreeMap<String, String>,
}

impl Setup {
    fn load(session: &Session, db: &Connection) -> Result<Self> {
        let r = session.request;
        trip::require_attempt_ready_state(db, r.attempt_id, None)?;
        let (project, manifest, guidance): (String, String, String) = db.query_row(
            "SELECT t.project_id,s.manifest_hash,json_extract(c.config_json,'$.guidance')
             FROM tasks t JOIN trip_project_state s ON s.project_id=t.project_id
             JOIN trip_config_revisions c ON c.id=s.active_config_revision_id AND c.project_id=t.project_id
             WHERE t.id=?1 AND s.readiness='ready'",
            [r.task_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let managed = manifest == crate::workflow_resources::workflow_hash();
        let package = if managed {
            trip::require_launch_guidance(db, r.attempt_id)?;
            BTreeMap::new()
        } else {
            installed(&session.root, &manifest)?
        };
        let mut guides = BTreeSet::new();
        for path in serde_json::from_str::<Vec<String>>(&guidance)? {
            ensure!(!package.contains_key(&path) && guides.insert(path), REVIEW);
        }
        Ok(Self {
            project,
            manifest,
            managed,
            guides,
            package,
        })
    }

    fn verified(
        &self,
        db: &Connection,
        attempt: &str,
        workspace: &str,
        root: &Path,
    ) -> Result<BTreeMap<String, String>> {
        let raw: String = db.query_row(
            "SELECT policy_json FROM workspaces WHERE attempt_id=?1 AND id=?2 AND path=?3",
            params![attempt, workspace, root.to_str().context(REVIEW)?],
            |row| row.get(0),
        )?;
        let policy = trip::validate_materialized_policy(&raw)?;
        let files: BTreeMap<String, String> = serde_json::from_value(policy["files"].clone())?;
        let mut folded = BTreeSet::new();
        ensure!(
            policy["kind"] == "activated_project"
                && policy["manifest_hash"] == self.manifest
                && (policy["workflow_storage"] == "application") == self.managed
                && files.len() == self.guides.len() + self.package.len()
                && files.iter().all(|(path, hash)| {
                    replay_path(path)
                        && folded.insert(path.to_ascii_lowercase())
                        && (self.guides.contains(path) || self.package.get(path) == Some(hash))
                }),
            REVIEW
        );
        trip::verified_policy_paths(root, &policy)?;
        Ok(files)
    }
}

pub(super) fn verify(
    session: &Session,
    db: &Connection,
    source: &Path,
    saved: &SnapshotManifest,
    project_root: &Path,
) -> Result<Overlay> {
    let r = session.request;
    let s = &r.point.source;
    let setup = Setup::load(session, db)?;
    let original = setup.verified(db, &s.attempt_id, &s.workspace_id, source)?;
    let files = setup.verified(db, r.attempt_id, r.workspace_id, &session.root)?;
    let mut overlay = Overlay::default();
    for change in &session.replay.changes {
        let path = &change.path;
        if !change
            .previous_path
            .iter()
            .chain([path])
            .any(|name| files.keys().any(|p| p.eq_ignore_ascii_case(name)))
        {
            continue;
        }
        let expected = files.get(path).context(REVIEW)?;
        let originals = r.comparison.original.iter().flat_map(|rev| &rev.changes);
        let replacements = r.steps.iter().filter_map(|step| step.replacement.as_ref());
        ensure!(
            original.get(path) == Some(expected)
                && single_addition(change, originals)
                && single_addition(change, replacements.flat_map(|rev| &rev.changes)),
            REVIEW
        );
        let entry = saved
            .entries
            .iter()
            .find(|e| &e.path == path)
            .context(REVIEW)?;
        let addition = Addition::read(&session.root, change, expected, entry)?;
        if setup.guides.contains(path) {
            let bytes = if setup.managed {
                ensure!(path == "AGENTS.md", REVIEW);
                let bytes = delivery::regular(&session.root.join(path), snapshot::FILE_LIMIT)?;
                trip::require_local_task_guide(db, &setup.project, r.task_id, &bytes)?;
                bytes
            } else {
                reservation::legacy_guide(db, r.attempt_id, project_root, path)?
            };
            ensure!(delivery::digest(&bytes) == *expected, REVIEW);
        }
        overlay.0.insert(path.clone(), addition);
    }
    Ok(overlay)
}
