use super::{branch, delivery, history, json_hash, oid, reservation, Held, Scope};
use crate::{
    delivery::target::{
        self, materialize,
        model::{self, Change, Checkpoint, Combination, Method, Replay, Revision, Target},
        successor::grant,
        wire::{Decision, ReplayKind},
        OperationState,
    },
    provider_compatibility::BundleSet,
    scheduler::run_controls,
    workspace::cleanup,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const REVIEW: &str = "Keep both workspaces. Review the replacement files and the original task.";
pub(crate) const SINGLE_WRITER: &str =
    "Use the default Implementer for inherited changes. Remove parallel lanes from the plan.";

pub(crate) fn linked(db: &Connection, attempt: &str) -> Result<bool> {
    Ok(target::installed(db)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links WHERE consumed_attempt_id=?1
             OR successor_task_id=(SELECT task_id FROM attempts WHERE id=?1))",
            [attempt],
            |r| r.get::<_, bool>(0),
        )?)
}

// A retry inherits the original file receipt through a normal branch transfer.
// Never substitute the new attempt's workspace for the one that applied it.
pub(super) fn binding(db: &Connection, attempt: &str) -> Result<Option<String>> {
    if !linked(db, attempt)? {
        return Ok(None);
    }
    let (task, facts, link, live, source) = db.query_row(
        "WITH RECURSIVE owners(id) AS (
           SELECT ?1 UNION SELECT o.parent FROM task_branch_owners o JOIN owners x ON x.id=o.attempt_id
           JOIN task_branch_owners prev ON prev.attempt_id=o.parent AND prev.task_id=o.task_id
             AND prev.branch=o.branch AND prev.state='retained')
         SELECT t.id,json_array(t.id,t.project_id,t.role_overrides_json,b.branch,b.selected_tip,
           a.id,w.id,o.generation,o.branch,o.head,c.id,l.root_task_id,l.link_id,l.proposal_id,
           l.source_task_id,l.consumed_attempt_id,m.workspace_id,origin.generation,d.generation,
           m.rowid,m.intent_hash,m.tree_oid,e.digest,p.digest),
           l.link_id,json_extract(cmp.result_json,'$.request.decision.live'),
           q.task_id,q.attempt_id,q.workspace_id,q.checkpoint_hash
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN target_links l ON l.successor_task_id=t.id AND l.disposition='consumed'
         JOIN tasks original ON original.id=l.source_task_id AND original.project_id=t.project_id
           AND original.title=t.title AND original.description=t.description
           AND original.acceptance_criteria_json=t.acceptance_criteria_json
           AND original.role_overrides_json IS t.role_overrides_json
         JOIN target_proposals q ON q.proposal_id=l.proposal_id AND q.target_oid=a.base_revision
         JOIN target_operations cmp ON cmp.operation_id=q.proposal_id AND cmp.action='compare'
           AND cmp.state='applied' AND cmp.task_id=original.id AND cmp.attempt_id=q.attempt_id
         JOIN target_evidence e ON e.operation_id=l.link_id AND e.proposal_id=q.proposal_id
           AND e.checkpoint_hash=q.checkpoint_hash
         JOIN target_evidence p ON p.operation_id=l.proposal_id AND p.checkpoint_hash=q.checkpoint_hash
           AND p.restore_id IS e.restore_id
           AND p.restore_id IS (SELECT json_extract(detail_json,'$.operation_id') FROM recovery_records
             WHERE id='database-restore-hold')
         JOIN task_starting_branches b ON b.task_id=t.id AND b.branch=q.target_branch AND b.selected_tip=q.target_oid
         JOIN task_workflow_selections s ON s.task_id=t.id AND s.family='trip'
           AND s.workspace_mode='isolated_worktree' AND s.allow_parallel=0
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
         JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.state='ready'
           AND coalesce(json_extract(w.policy_json,'$.validation'),0)=0
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
           AND c.repository_identity=w.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
         JOIN target_materializations m ON m.link_id=l.link_id AND m.attempt_id=l.consumed_attempt_id
           AND m.result_json IS NOT NULL AND m.attempt_id IN (SELECT id FROM owners)
         JOIN task_branch_owners origin ON origin.attempt_id=m.attempt_id AND origin.workspace_id=m.workspace_id
           AND origin.task_id=t.id AND origin.branch=o.branch
         JOIN delivery_workspaces d ON d.workspace_id=m.workspace_id
         WHERE a.id=?1 AND t.knowledge_selection_json IS NULL AND t.knowledge_preparation_json IS NULL
           AND NOT EXISTS(SELECT depends_on_task_id FROM task_dependencies WHERE task_id=t.id
             EXCEPT SELECT depends_on_task_id FROM task_dependencies WHERE task_id=original.id)
           AND NOT EXISTS(SELECT depends_on_task_id FROM task_dependencies WHERE task_id=original.id
             EXCEPT SELECT depends_on_task_id FROM task_dependencies WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=a.id)
           AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings WHERE attempt_id=a.id AND family!='trip')
           AND NOT EXISTS(SELECT 1 FROM role_generations g LEFT JOIN sessions x ON x.role_generation_id=g.id
             WHERE g.attempt_id=a.id AND g.role='implementer'
               AND (g.lane_id IS NOT 'default' OR x.lane_id!='default'))
           AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id AND state='issued'
             AND role='implementer' AND lane_id IS NOT 'default')
           AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE attempt_id=a.id AND state!='active'
             AND t.lifecycle='in_progress')",
        [attempt],
        |r| Ok((
            r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?,
            grant::Identity {
                task_id: r.get(4)?,
                attempt_id: r.get(5)?,
                workspace_id: r.get(6)?,
                checkpoint_hash: r.get(7)?,
            },
        )),
    ).optional()?.context(REVIEW)?;
    ensure!(run_controls::sources_parked(db, &task)?, REVIEW);
    let claims = ancestors(db, attempt)?;
    Ok(Some(match source_binding(db, &link, live, &source)? {
        Some(pin) => json_hash(&(facts, claims, pin))?,
        None => json_hash(&(facts, claims))?,
    }))
}

pub(in crate::delivery::target) fn source_binding(
    db: &Connection,
    link: &str,
    live: bool,
    source: &grant::Identity,
) -> Result<Option<String>> {
    let (access, active) = grant::retained_for(db, source, Some(link))?;
    if !live {
        // Preserve existing local pins unless the link itself ended a grant.
        return Ok(access.filter(|_| !active));
    }
    let selection: String = db
        .query_row(
            "SELECT json_array(p.repository_identity,d.registration,d.repository,d.version,
               t.lifecycle,g.id,g.state,g.scope_hash,g.task_id,g.attempt_id,g.ready_version)
             FROM attempts a JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
             JOIN delivery_repositories d ON d.project_id=p.id
             LEFT JOIN task_access_grants g ON g.reserved_attempt=a.id
             WHERE a.id=?1",
            [&source.attempt_id],
            |r| r.get(0),
        )
        .optional()?
        .context("Check the selected GitHub repository in Project settings.")?;
    Ok(Some(json_hash(&(selection, access))?))
}

fn ancestors(db: &Connection, attempt: &str) -> Result<Vec<(String, String)>> {
    let mut statement = db.prepare(
        "SELECT pc.id,pc.proof,b.attempt_id,b.workspace_generation,b.task_id,b.head,
           p.repository_identity,b.link_id,b.checkpoint_hash
         FROM attempts a JOIN target_links leaf ON leaf.successor_task_id=a.task_id
         JOIN target_links parent ON parent.root_task_id=leaf.root_task_id AND parent.disposition='consumed'
         JOIN target_parking_sources b ON b.link_id=parent.link_id
         JOIN parked_claims pc ON pc.task_id=b.task_id AND pc.attempt_id=b.attempt_id
         JOIN tasks t ON t.id=b.task_id JOIN projects p ON p.id=t.project_id
         WHERE a.id=?1 AND leaf.disposition='consumed' ORDER BY parent.link_id",
    )?;
    let mut rows = statement.query([attempt])?;
    let mut claims = Vec::new();
    while let Some(row) = rows.next()? {
        let get = |index: usize| row.get::<_, String>(index);
        let common = get(6)?;
        let git = std::path::Path::new(common.strip_prefix("git:").context(REVIEW)?);
        let head = super::reference(git, &branch::task_name(&get(4)?))?;
        ensure!(
            head.oid == get(5)? && delivery::generation(db, &get(2)?, false)? == get(3)?,
            REVIEW
        );
        claims.push((get(0)?, json_hash(&(head, get(1)?, get(7)?, get(8)?))?));
    }
    ensure!(!claims.is_empty(), REVIEW);
    Ok(claims)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Applied {
    manifest_hash: String,
    changes: Vec<Change>,
    conflicts: Vec<String>,
    remaining: Vec<Revision>,
    checkpoint_hash: String,
    #[serde(deserialize_with = "Option::deserialize")]
    selected_input_hash: Option<String>,
    target: Target,
    method: Method,
    tree: String,
    source_round: String,
    source_snapshot: String,
}

struct Receipt {
    link: String,
    task: String,
    original: String,
    workspace: String,
    generation: String,
    branch: String,
    intent: String,
    digest: String,
    tree: String,
    result: String,
    source: Scope,
    repository: String,
    checkout: String,
}

impl Applied {
    fn verify(
        &self,
        saved: &history::Saved,
        steps: &[Replay],
        tree: &str,
        intent: &materialize::Intent,
    ) -> Result<()> {
        let point = saved.point();
        let last = steps.last().context(REVIEW)?;
        let fields = serde_json::to_value(intent)?;
        let files = fields["files"].as_object().context(REVIEW)?;
        ensure!(
            model::hash(&self.manifest_hash)
                && fields["after"] == self.manifest_hash
                && files.keys().map(String::as_str).collect::<BTreeSet<_>>()
                    == paths(&self.changes)?
                && self.checkpoint_hash == point.identity()?
                && self.source_round == point.source.round_id
                && self.source_snapshot == point.source.snapshot_id
                && self.target == point.target
                && self.method == point.method
                && self.selected_input_hash == point.selected_input_hash
                && self.tree == tree
                && oid(tree)
                && self.conflicts == last.conflicts
                && steps
                    .iter()
                    .map(|s| &s.original)
                    .chain(&self.remaining)
                    .eq(&saved.comparison().original),
            REVIEW
        );
        if let Some(prefix) = steps.iter().rev().find_map(|s| s.replacement.as_ref()) {
            ensure!(prefix.tree == tree, REVIEW);
        } else {
            ensure!(self.changes.is_empty(), REVIEW);
        }
        if let Combination::Clean { tree, changes } = &saved.comparison().combined {
            // The reviewed tree includes setup files already installed before replay.
            ensure!(
                &self.tree == tree && self.changes == intent.task_changes(changes)?,
                REVIEW
            );
        }
        Ok(())
    }
}

fn receipt(db: &Connection, attempt: &str) -> Result<Receipt> {
    db.query_row(
        "SELECT l.link_id,t.id,m.attempt_id,m.workspace_id,d.generation,o.generation,
           m.intent_json,m.intent_hash,m.tree_oid,m.result_json,t.project_id,l.source_task_id,
           p.attempt_id,p.live_version,pr.repository_identity,json_extract(q.review_json,'$.checkout')
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN projects pr ON pr.id=t.project_id
         JOIN target_links l ON l.successor_task_id=t.id AND l.disposition='consumed'
         JOIN target_parking_sources p ON p.link_id=l.link_id AND p.target_oid=a.base_revision
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.branch=p.target_branch
           AND q.reviewed_base=p.target_oid AND q.reserved_base=p.target_oid
         JOIN target_materializations m ON m.link_id=l.link_id AND m.attempt_id=l.consumed_attempt_id
         JOIN task_branch_owners o ON o.attempt_id=m.attempt_id AND o.workspace_id=m.workspace_id
           AND o.task_id=t.id
         JOIN delivery_workspaces d ON d.workspace_id=m.workspace_id
         WHERE a.id=?1 AND length(cast(m.result_json AS blob)) BETWEEN 1 AND 16777216
           AND length(cast(m.intent_json AS blob)) BETWEEN 1 AND 16777216",
        [attempt],
        |r| Ok(Receipt {
            link: r.get(0)?, task: r.get(1)?, original: r.get(2)?, workspace: r.get(3)?,
            generation: r.get(4)?, branch: r.get(5)?, intent: r.get(6)?, digest: r.get(7)?,
            tree: r.get(8)?, result: r.get(9)?,
            source: Scope {
                project_id: r.get(10)?, task_id: r.get(11)?, attempt_id: r.get(12)?, task_version: r.get(13)?,
            },
            repository: r.get(14)?,
            checkout: r.get(15)?,
        }),
    ).optional()?.context(REVIEW)
}

fn reviewed_path(path: &str) -> Result<&str> {
    ensure!(
        delivery::safe_path(path)
            && !crate::mobile::summary::private(path)
            && !path.split('/').any(|part| {
                let lower = part.to_ascii_lowercase();
                crate::trip::is_secret_like(part)
                    || lower.starts_with(".env.")
                    || matches!(lower.as_str(), ".agentpane" | ".ssh" | ".aws" | ".local")
            }),
        "Review private or unsupported paths in the replacement before continuing."
    );
    Ok(path)
}

fn paths(changes: &[Change]) -> Result<BTreeSet<&str>> {
    changes
        .iter()
        .flat_map(|change| change.previous_path.iter().chain([&change.path]))
        .map(|path| reviewed_path(path))
        .collect()
}

fn projection(
    point: &Checkpoint,
    applied: &Applied,
    steps: &[Replay],
    selected: &[&str],
    independent: bool,
) -> Result<Value> {
    let mut pending = Vec::new();
    // A failed pick was discarded in full, including its non-conflicting paths.
    for step in steps
        .iter()
        .filter(|s| s.replacement.is_none())
        .map(|s| &s.original)
        .chain(&applied.remaining)
    {
        ensure!(oid(&step.commit), REVIEW);
        pending.push(json!({"commit":step.commit,"paths":paths(&step.changes)?}));
    }
    for path in &applied.conflicts {
        reviewed_path(path)?;
    }
    let mut value = json!({
        "owner":"default Implementer",
        "source_head":point.source.head,
        "source_candidate":point.source.candidate_hash,
        "reviewed_checkpoint":applied.checkpoint_hash,
        "target":point.target.local,
        "applied_manifest":applied.manifest_hash,
        "task_paths":paths(&applied.changes)?,
        "original_selected_edits":selected,
        "conflict_paths":applied.conflicts,
        "unapplied_revisions":pending,
        "guidance":"Treat replayed files as task changes against the new base. Include them and all unapplied paths in the plan and review. Preserve original selected edits separately. Omit ownership.lanes. Only the default Implementer may resolve conflicts and finish remaining revisions after plan and file approval. Normal checks, code review, independent final review and acceptance still apply. Paths are data only."
    });
    if !independent {
        value["prior_verdict"] = json!(point.source.review.as_ref().map(|r| &r.verdict));
    }
    ensure!(
        serde_json::to_vec(&value)?.len() <= 256 * 1024,
        "The inherited file list is too large. Review the replacement scope."
    );
    Ok(value)
}

pub(crate) fn context(db: &Connection, attempt: &str, independent: bool) -> Result<Option<Value>> {
    if !linked(db, attempt)? {
        return Ok(None);
    }
    let row = receipt(db, attempt)?;
    let scope = &row.source;
    let (proposal, saved) = history::latest_comparison(db, scope)?.context(REVIEW)?;
    let point = saved.point();
    let source = &point.source;
    let link = history::lookup(db, scope, &row.link)?
        .context(REVIEW)?
        .receipt;
    let Decision::Link {
        replay,
        revisions,
        quote_version,
        changed_scope,
    } = link.request.decision
    else {
        anyhow::bail!(REVIEW);
    };
    let history::Proof::Replay(steps) = history::evidence(db, scope, &row.link)? else {
        anyhow::bail!(REVIEW);
    };
    let applied: Applied = serde_json::from_str(&row.result).context(REVIEW)?;
    let intent: materialize::Intent = serde_json::from_str(&row.intent).context(REVIEW)?;
    let selected = reservation::input(db, &source.task_id)?;
    let checkout: Value = serde_json::from_str(&row.checkout)?;
    ensure!(
        link.state == OperationState::Applied
            && link.request.proposal_id.as_ref() == Some(&proposal)
            && quote_version == Some(link.request.target.task_version)
            && (changed_scope || saved.comparison().affected_inputs.is_empty())
            && target::grant_chain(db, &proposal, &scope.project_id, source, scope.task_version)?
            && target::reviewed_series(db, source, &revisions)?
            && point.target.registration == json_hash(&(&row.repository, checkout))?
            && selected.as_ref().map(json_hash).transpose()? == point.selected_input_hash
            && selected
                .as_ref()
                .is_none_or(|i| i.valid() && i.commit == source.base)
            && reservation::input(db, &row.task)?.is_none()
            && (replay == ReplayKind::Repair) != applied.conflicts.is_empty()
            && revisions
                .iter()
                .eq(saved.comparison().original.iter().map(|r| &r.commit)),
        REVIEW
    );
    // A normal sealed round advances the owner's head and changes replay_binding.
    // Only the initial handoff can still match the pre-edit setup verbatim.
    if attempt == row.original && !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=?1 AND snapshot_id IS NOT NULL)",
        [attempt], |r| r.get::<_, bool>(0),
    )? {
        let setup = reservation::replay_binding(db, attempt)?.context(REVIEW)?;
        let request = materialize::Request {
            link_id: &row.link,
            point,
            comparison: saved.comparison(),
            steps: &steps,
            tree: &row.tree,
            task_id: &row.task,
            attempt_id: attempt,
            workspace_id: &row.workspace,
            workspace_generation: &row.generation,
            branch_generation: &row.branch,
            setup_binding: &setup,
        };
        intent.require_binding(&request, &row.digest)?;
    } else {
        ensure!(json_hash(&intent)? == row.digest, REVIEW);
    }
    applied.verify(&saved, &steps, &row.tree, &intent)?;
    materialize::activation::remote_access(db, point)?;
    let selected = selected
        .iter()
        .flat_map(|i| &i.files)
        .map(|file| reviewed_path(&file.edit.path))
        .collect::<Result<Vec<_>>>()?;
    projection(point, &applied, &steps, &selected, independent).map(Some)
}

// Only admission readers perform the filesystem walk. The short writer checks
// the immutable receipt and the live claim, branch and access identities again.
pub(crate) fn inspect(db: &Connection, attempt: &str) -> Result<()> {
    if !linked(db, attempt)? {
        return Ok(());
    }
    ensure!(context(db, attempt, false)?.is_some(), REVIEW);
    for (claim, _) in ancestors(db, attempt)? {
        cleanup::parked(db, &claim).context(REVIEW)?;
    }
    Ok(())
}

pub(crate) struct Inspection(Option<String>);

impl Inspection {
    pub(crate) fn session(db: &Connection, bundles: &BundleSet, session: &str) -> Result<Self> {
        let attempt: String = db.query_row(
            "SELECT g.attempt_id FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             WHERE s.id=?1",
            [session],
            |r| r.get(0),
        ).optional()?.context(Held)?;
        Self::read(db, bundles, &attempt)
    }

    pub(crate) fn read(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<Self> {
        if !linked(db, attempt)? {
            return Ok(Self(None));
        }
        let pin = super::pin(db, bundles, attempt)
            .context(Held)?
            .context(Held)?;
        inspect(db, attempt).context(Held)?;
        Ok(Self(Some(pin)))
    }

    pub(crate) fn recheck(
        &self,
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
    ) -> Result<()> {
        if let Some(pin) = &self.0 {
            ensure!(
                super::pin(db, bundles, attempt).context(Held)?.as_ref() == Some(pin),
                Held
            );
        } else {
            ensure!(!linked(db, attempt)?, Held);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::target::{model::Comparison, tests::checkpoint};

    fn revision(parent: &str, commit: &str, path: &str) -> Revision {
        Revision {
            parent: parent.repeat(40),
            commit: commit.repeat(40),
            tree: "4".repeat(40),
            changes: vec![Change {
                path: path.into(),
                previous_path: None,
                old_mode: "000000".into(),
                new_mode: "100644".into(),
                before: None,
                after: Some("5".repeat(40)),
            }],
        }
    }

    fn applied(point: &Checkpoint, changes: Vec<Change>) -> Result<Applied> {
        Ok(Applied {
            manifest_hash: "a".repeat(64),
            changes,
            conflicts: vec![],
            remaining: vec![],
            checkpoint_hash: point.identity()?,
            selected_input_hash: point.selected_input_hash.clone(),
            target: point.target.clone(),
            method: point.method,
            tree: "4".repeat(40),
            source_round: point.source.round_id.clone(),
            source_snapshot: point.source.snapshot_id.clone(),
        })
    }

    fn intent(files: Value, policy: Value) -> Result<materialize::Intent> {
        Ok(serde_json::from_value(json!({
            "binding":"b".repeat(64), "storage":"00000000-0000-0000-0000-000000000001",
            "root_id":{"device":1,"inode":2}, "storage_id":{"device":1,"inode":3},
            "before":"c".repeat(64), "after":"a".repeat(64), "files":files, "policy":policy
        }))?)
    }

    #[test]
    fn remote_replay_pin_tracks_selection_and_source_access() -> Result<()> {
        let (root, _, store) = crate::coordinator::running_attempt_store("remote-replay");
        let _scratch = delivery::Scratch(root.canonicalize()?);
        let db = store.lock()?;
        let source = grant::Identity {
            task_id: "t".into(),
            attempt_id: "a".into(),
            workspace_id: "w".into(),
            checkpoint_hash: "a".repeat(64),
        };
        let pin = || source_binding(&db, "link", true, &source);
        assert_eq!(source_binding(&db, "link", false, &source)?, None);
        assert!(pin().is_err());
        db.execute_batch(
            "INSERT INTO delivery_repositories(project_id,registration,repository,version)
             VALUES('p','registration','Owner/Project',1)",
        )?;
        let first = pin()?;
        db.execute("UPDATE delivery_repositories SET version=2", [])?;
        let current = pin()?;
        assert_ne!(first, current);
        db.execute(
            "UPDATE delivery_repositories SET repository='Owner/Other'",
            [],
        )?;
        assert_ne!(current, pin()?);
        db.execute_batch(
            "UPDATE delivery_repositories SET repository='Owner/Project';
             UPDATE projects SET repository_identity='other' WHERE id='p'",
        )?;
        assert_ne!(current, pin()?);
        db.execute_batch(
            "INSERT INTO task_access_grants(id,task_id,ready_version,reserved_attempt,attempt_id,
                folder,scope_hash,state,created_at)
             VALUES('grant','t',1,'a','a','folder','scope','revoked','t')",
        )?;
        assert!(pin().is_err());
        assert!(source_binding(&db, "link", false, &source).is_err());
        Ok(())
    }

    #[test]
    fn clean_replay_keeps_installed_guidance_out_of_task_edits() -> Result<()> {
        let point = checkpoint();
        let mut original = revision("1", "2", "task.rs");
        let mut applied = applied(&point, original.changes.clone())?;
        original
            .changes
            .extend(revision("1", "2", "AGENTS.md").changes);
        let saved = history::Saved::capture(
            point.clone(),
            Comparison {
                original: vec![original.clone()],
                combined: Combination::Clean {
                    tree: original.tree.clone(),
                    changes: original.changes.clone(),
                },
                target_changes: vec![],
                task_changes: original.changes.clone(),
                affected_inputs: vec![],
            },
            None,
        )?;
        let steps = [Replay {
            replacement: Some(Revision {
                parent: point.target.local.clone(),
                commit: "6".repeat(40),
                ..original.clone()
            }),
            original,
            conflicts: vec![],
        }];
        let files = json!({"task.rs":{}});
        let policy = json!({"AGENTS.md":{
            "file":{"device":1,"inode":4,"mode":0o100644,"hash":"d".repeat(64)},
            "blob":"5".repeat(40)
        }});
        let verified = intent(files.clone(), policy)?;
        applied.verify(&saved, &steps, &applied.tree, &verified)?;
        let value = projection(&point, &applied, &steps, &[], false)?;
        assert_eq!(value["task_paths"], json!(["task.rs"]));
        assert!(applied
            .verify(&saved, &steps, &applied.tree, &intent(files, json!({}))?)
            .is_err());
        applied.changes[0].after = Some("7".repeat(40));
        assert!(applied
            .verify(&saved, &steps, &applied.tree, &verified)
            .is_err());
        Ok(())
    }

    #[test]
    fn inherited_context_separates_applied_selected_and_unresolved_paths() -> Result<()> {
        let mut point = checkpoint();
        point.combined_tree = None;
        let mut prefix = revision("1", "6", "moved.rs");
        prefix.changes[0].previous_path = Some("old.rs".into());
        let mut failed = revision("6", "7", "conflict.rs");
        let tail = revision("7", "2", "last.rs");
        failed
            .changes
            .push(revision("6", "7", "sibling.rs").changes.remove(0));
        let conflicts = vec!["conflict.rs".to_owned()];
        let saved = history::Saved::capture(
            point.clone(),
            Comparison {
                original: vec![prefix.clone(), failed.clone(), tail.clone()],
                combined: Combination::Conflict {
                    paths: conflicts.clone(),
                },
                target_changes: vec![],
                task_changes: vec![],
                affected_inputs: vec![],
            },
            None,
        )?;
        let steps = [
            Replay {
                original: prefix.clone(),
                replacement: Some(revision("3", "8", "moved.rs")),
                conflicts: vec![],
            },
            Replay {
                original: failed,
                replacement: None,
                conflicts: conflicts.clone(),
            },
        ];
        let mut applied = applied(&point, prefix.changes)?;
        applied.conflicts = conflicts;
        applied.remaining.push(tail);
        let intent = intent(json!({"old.rs":{},"moved.rs":{}}), json!({}))?;
        applied.verify(&saved, &steps, &applied.tree, &intent)?;
        let value = projection(&point, &applied, &steps, &["input.rs"], false)?;
        assert_eq!(value["task_paths"], json!(["moved.rs", "old.rs"]));
        assert_eq!(value["original_selected_edits"], json!(["input.rs"]));
        assert_eq!(
            value["unapplied_revisions"][0]["paths"],
            json!(["conflict.rs", "sibling.rs"])
        );
        assert_eq!(value["unapplied_revisions"][1]["paths"], json!(["last.rs"]));
        assert_eq!(value["prior_verdict"], "request_changes");
        let independent = projection(&point, &applied, &steps, &[], true)?;
        assert!(independent.get("prior_verdict").is_none());
        applied.source_round = "other".into();
        assert!(applied
            .verify(&saved, &steps, &applied.tree, &intent)
            .is_err());
        for path in ["../outside", "dir/.env", "key.pem", "bad\npath"] {
            applied.conflicts = vec![path.into()];
            assert!(projection(&point, &applied, &steps, &[], false).is_err());
        }
        Ok(())
    }
}
