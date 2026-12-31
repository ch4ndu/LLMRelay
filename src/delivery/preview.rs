use super::*;
use crate::snapshot::SnapshotManifest;
use transport::Transport;

pub(super) struct Local {
    pub trip: bool,
    pub confirmation: Option<String>,
    pub version: i64,
    pub input: Option<workspace::overlay::Input>,
    pub repo: RepositoryInfo,
    pub head: String,
    pub base: String,
    pub branch: String,
    pub target: String,
    pub repository: String,
    pub registration: String,
    pub generation: String,
    pub key: String,
    pub policy: String,
    pub checks: Vec<String>,
    pub reviews: Vec<String>,
    pub hook: Option<Vec<u8>>,
    pub rounds: Vec<Revision>,
    pub excluded: setup::Exclusions,
}

pub(super) struct Revision {
    pub parent: String,
    pub commit: String,
    tree: String,
    manifest: SnapshotManifest,
}

pub(super) fn local(app: &Application, t: &Request) -> Result<Local> {
    read(app, t, None)
}

pub(super) fn read(app: &Application, t: &Request, prior: Option<&str>) -> Result<Local> {
    ensure!(
        app.dispatch_enabled() && !app.is_draining(),
        "Wait for the service to be ready."
    );
    app.store.require_execution_unheld("publication")?;
    round::live(&app.store, &t.attempt_id)?;
    let reader = Store::open_current_readonly(&app.paths.database)?;
    let db = reader.lock()?;
    ensure!(
        !db.query_row(crate::review::ACTIVE_WRITER_SQL, [&t.attempt_id], |row| row
            .get::<_, bool>(0))?,
        "Wait for the task writer to stop."
    );
    let project = t.project_id.as_deref().context("Missing project.")?;
    let identity: String = db.query_row(
        "SELECT repository_identity FROM projects WHERE id=?1",
        [project],
        |row| row.get(0),
    )?;
    journal::require_available(&db, &identity, &t.task_id)?;
    let RepositoryChoices {
        settings,
        registration,
        config_hash,
        ..
    } = repositories(&db, project)?;
    ensure!(
        settings["reason"] == "",
        "Git settings changed. Select an available GitHub repository in Project settings."
    );
    let repository = settings["selected"]
        .as_str()
        .context("Select a repository.")?
        .to_owned();
    let accepted = crate::snapshot::comparison::accepted_manifest(&db, t)?;
    let decided = crate::workflow::task_access::accepted_result(&db)?.accepted;
    let (base, target, version, candidate_id, complete): (String, String, i64, String, bool) = db.query_row(
        &format!(
            "SELECT a.base_revision,q.branch,t.version,b.snapshot_id,c.state='complete'
         FROM tasks t JOIN attempts a ON a.task_id=t.id
         JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id AND s.manifest_hash=a.candidate_hash
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
         JOIN task_branch_owners o ON o.attempt_id=a.id AND o.workspace_id=s.workspace_id AND o.state='owned'
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id
           AND (c.state='running' OR (c.state='complete' AND EXISTS(
             SELECT 1 FROM operation_receipts r WHERE r.operation_kind='pull_request_v5'
               AND r.actor_key=t.id AND r.operation_id=?6
               AND json_extract(r.result_json,'$.target.snapshot_id')=s.id
               AND json_extract(r.result_json,'$.generation')=o.generation
               AND json_extract(r.result_json,'$.head')=o.head)))
         JOIN workspaces w ON w.id=o.workspace_id AND w.state='ready' AND w.repository_identity=c.repository_identity
         JOIN sealed_local_candidates b ON b.attempt_id=a.id AND b.candidate_hash=a.candidate_hash
         JOIN snapshots candidate ON candidate.id=b.snapshot_id AND candidate.attempt_id=a.id
           AND candidate.kind='candidate' AND candidate.complete=1 AND candidate.workspace_id=s.workspace_id
           AND candidate.original_base=s.original_base AND candidate.candidate_head=s.candidate_head
           AND candidate.snapshot_base=s.snapshot_base AND candidate.workspace_hash=s.workspace_hash
           AND candidate.manifest_hash=s.manifest_hash AND candidate.manifest_json=s.manifest_json
         WHERE t.project_id=?1 AND t.id=?2 AND a.id=?3 AND s.id=?4 AND s.manifest_hash=?5
           AND s.complete=1 AND s.workspace_hash=s.manifest_hash AND s.candidate_head=o.head AND s.original_base=a.base_revision
           AND s.snapshot_base=o.head
           AND t.lifecycle='done' AND t.archived_at IS NULL AND a.status='done' AND {decided}
           AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM chat_project_leases WHERE project_id=t.project_id)
           AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id AND kind IN ('pause_now','cancel')
              AND state NOT IN ('rejected','finished','cancelled','superseded'))
           AND NOT EXISTS(SELECT 1 FROM attempts newer WHERE newer.task_id=t.id AND newer.rowid>a.rowid)
           AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
           AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id AND status IN ('running','launch_reserved','launch_ambiguous','recovery_required'))"
        ),
        params![project, t.task_id, t.attempt_id, t.snapshot_id, t.candidate_hash, prior],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
        .context("Review the current accepted task branch and resolve outstanding operations.")?;
    let confirmation = if complete {
        ensure!(
            dependencies::current_owner(&db, &t.task_id, &t.attempt_id)?,
            "Check the original task and its replacement before confirming publication."
        );
        Some(prior.context("Check the previous publication.")?.to_owned())
    } else {
        None
    };
    let owner = workspace::branch::Owner::for_round(&db, &t.attempt_id, None)?;
    let input = workspace::reservation::input(&db, &t.task_id)?;
    let input_baseline = if let Some(input) = &input {
        let id = accepted
            .baseline_snapshot_id
            .as_deref()
            .context("Missing selected input.")?;
        let baseline = workspace::overlay::baseline(&db, &t.task_id, id, &base)?;
        ensure!(
            input.commit == base
                && crate::snapshot::task_changed_paths(&baseline, &accepted)?
                    == accepted.task_changed_paths,
            "The selected input or worker changes differ from review."
        );
        Some(baseline)
    } else {
        ensure!(
            accepted.baseline_snapshot_id.is_none(),
            "Missing input approval."
        );
        None
    };
    let generation: String = db.query_row(
        "SELECT generation FROM task_branch_owners WHERE attempt_id=?1",
        [&t.attempt_id],
        |r| r.get(0),
    )?;
    owner.verify()?;
    ensure!(
        owner.task == t.task_id && owner.name == workspace::branch::task_name(&t.task_id),
        "Check the owned publication branch."
    );
    let policy = workspace::reservation::commit_key(&db, &owner.task)?;
    let (family, ids) = checks::evidence(&db, t)?;
    let excluded = setup::exclusions(&db, &t.attempt_id)?;
    let mut stmt=db.prepare("WITH RECURSIVE lineage(id) AS (SELECT ?1 UNION SELECT o.parent FROM task_branch_owners o
        JOIN lineage l ON l.id=o.attempt_id WHERE o.task_id=?2 AND o.parent IS NOT NULL)
        SELECT r.attempt_id,r.freeze_id,r.proof,r.parent,r.commit_oid,r.tree,r.candidate_hash,s.manifest_json
        FROM local_review_rounds r JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=r.attempt_id
        AND s.complete=1 AND s.kind='candidate' AND s.manifest_hash=r.candidate_hash AND s.workspace_hash=r.candidate_hash
        JOIN freeze_intents f ON f.id=r.freeze_id AND f.result_snapshot_id=s.id AND f.state='complete'
        WHERE r.attempt_id IN lineage AND r.changed=1 ORDER BY r.rowid LIMIT 65")?;
    let mut rows = stmt.query(params![t.attempt_id, t.task_id])?;
    let mut rounds = Vec::new();
    let mut expected = base.clone();
    while let Some(r) = rows.next()? {
        let get = |i: usize| r.get::<_, String>(i);
        let (parent, commit, tree, hash) = (get(3)?, get(4)?, get(5)?, get(6)?);
        ensure!(
            rounds.len() < 64,
            "Keep this task local. Publication supports up to 64 changed review commits."
        );
        ensure!(
            parent == expected && oid(&commit) && oid(&tree),
            "Check the complete task history."
        );
        round::published_source(
            &db,
            &get(0)?,
            &get(1)?,
            &get(2)?,
            (&parent, &commit, &tree),
            &hash,
        )?;
        let manifest: SnapshotManifest = serde_json::from_str(&get(7)?)?;
        if let Some(baseline) = &input_baseline {
            ensure!(
                manifest.baseline_snapshot_id == accepted.baseline_snapshot_id
                    && crate::snapshot::task_changed_paths(baseline, &manifest)?
                        == manifest.task_changed_paths,
                "A review round has different input or worker changes."
            );
        }
        ensure!(
            json_hash(&manifest)? == hash
                && manifest.original_base == base
                && manifest.candidate_head == commit
                && manifest.repository_identity == owner.repo.identity
                && manifest.entries.len() <= 8192,
            "The reviewed inventory changed."
        );
        expected.clone_from(&commit);
        rounds.push(Revision {
            parent,
            commit,
            tree,
            manifest,
        });
    }
    ensure!(
        !rounds.is_empty() && expected == owner.head,
        "No complete local change history."
    );
    drop(rows);
    drop(stmt);
    let target_revision = publication::combined::revision(&db, &t.task_id)?;
    drop(db);
    ensure!(
        accepted.original_base == base
            && accepted.candidate_head == owner.head
            && accepted.repository_identity == owner.repo.identity
            && Uuid::parse_str(&candidate_id)?.to_string() == candidate_id
            && (candidate_id == t.snapshot_id) == (family == "single_agent"),
        "The accepted result no longer matches the sealed task revision."
    );
    let snapshots = app.paths.artifacts.join("snapshots");
    ensure!(
        snapshots.canonicalize()? == snapshots,
        "Review saved snapshot storage."
    );
    if let Some(baseline) = &input_baseline {
        let id = accepted
            .baseline_snapshot_id
            .as_deref()
            .context("Missing input baseline.")?;
        ensure!(
            Uuid::parse_str(id)?.to_string() == id,
            "Invalid input baseline."
        );
        crate::snapshot::verify_saved(baseline, &json_hash(baseline)?, &snapshots.join(id), None)?;
        ensure!(
            crate::snapshot::clean_candidate_commit(&owner.repo, baseline)?.as_ref() == Some(&base),
            "The saved input differs from its commit."
        );
    }
    crate::snapshot::verify_saved(
        &accepted,
        &t.candidate_hash,
        &snapshots.join(&candidate_id),
        None,
    )
    .context("The saved review candidate changed. Review the task again.")?;
    if candidate_id != t.snapshot_id {
        crate::snapshot::verify_saved(
            &accepted,
            &t.candidate_hash,
            &snapshots.join(&t.snapshot_id),
            None,
        )
        .context("The saved accepted result changed. Review the task again.")?;
    }
    let path = owner.repo.common_directory.join("hooks/pre-push");
    let hook = if path.try_exists()? {
        let meta = fs::symlink_metadata(&path)?;
        ensure!(meta.is_file(), "Review the pre-push hook.");
        if meta.mode() & 0o111 != 0 {
            let bytes = regular(&path, 65536)?;
            ensure!(
                meta.mode() & 0o7122 == 0o100
                    && bytes.starts_with(b"#!/bin/sh\n")
                    && !bytes.contains(&0)
                    && cfg!(target_os = "macos")
                    && Path::new("/usr/bin/sandbox-exec").is_file(),
                "Unsupported pre-push hook."
            );
            Some(bytes)
        } else {
            None
        }
    } else {
        ensure!(
            matches!(fs::symlink_metadata(&path),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
            "Review the pre-push hook."
        );
        None
    };
    let history: Vec<_> = rounds
        .iter()
        .map(|r| (&r.parent, &r.commit, &r.tree))
        .collect();
    let key = json_hash(&(
        version,
        target_revision,
        &input,
        &candidate_id,
        config_hash,
        settings,
        &registration,
        &policy,
        owner.proof,
        &generation,
        &owner.head,
        &history,
        &ids,
        &family,
        hook.as_deref().map(digest),
    ))?;
    let reviews = if family == "trip" {
        vec![
            "Code review approved".into(),
            "Fresh final review approved".into(),
        ]
    } else {
        vec!["Single agent result accepted by the user".into()]
    };
    Ok(Local {
        version,
        confirmation,
        trip: family == "trip",
        input,
        repo: owner.repo,
        head: expected,
        branch: owner.name,
        base,
        target,
        repository,
        registration,
        generation,
        key,
        hook,
        policy,
        checks: vec![format!("{} required checks passed", ids.len())],
        reviews,
        rounds,
        excluded,
    })
}

pub(super) fn files(
    client: &Transport,
    root: &Path,
    from: &str,
    to: &str,
    excluded: &setup::Exclusions,
    mut portable: Option<(&mut service::Inventory, &dyn service::Policy)>,
) -> Result<Vec<Value>> {
    let data = client.git.run(
        root,
        &[
            "diff-tree",
            "--raw",
            "--no-abbrev",
            "--no-commit-id",
            "-r",
            "-z",
            "--no-renames",
            from,
            to,
            "--",
        ],
    )?;
    let mut parts = data.split(|b| *b == 0);
    let mut files = Vec::new();
    let mut total = 0usize;
    while let Some(header) = parts.next().filter(|h| !h.is_empty()) {
        ensure!(
            portable.as_ref().is_none_or(|(_, policy)| policy.allowed()),
            "Review stopped."
        );
        let fields = std::str::from_utf8(header)?
            .trim_start_matches(':')
            .split_whitespace()
            .collect::<Vec<_>>();
        let path = std::str::from_utf8(parts.next().context("Missing path.")?)?;
        excluded.check(path.as_bytes())?;
        ensure!(
            files.len() < 256,
            "Reduce the change to at most 256 paths per commit and overall."
        );
        ensure!(
            fields.len() == 5
                && safe_path(path)
                && !excluded.paths.iter().any(|p| p.eq_ignore_ascii_case(path)),
            "Review excluded or unsupported files."
        );
        let read = |mode: &str, id: &str| -> Result<Option<Vec<u8>>> {
            if mode == "000000" {
                return Ok(None);
            }
            ensure!(
                matches!(mode, "100644" | "100755") && oid(id),
                "Unsupported file mode."
            );
            if portable.is_some() {
                ensure!(
                    mode == "100644",
                    "Review executable or mode changes locally."
                );
            }
            let bytes = git::output(
                client.git.private_git(root)?.args(["cat-file", "blob", id]),
                root,
                &[],
                if portable.is_some() {
                    32769
                } else {
                    crate::snapshot::FILE_LIMIT + 1
                },
            )
            .context("Check the reviewed file and keep each version within 10 MiB.")?;
            excluded.check_file(path, &bytes)?;
            Ok(Some(bytes))
        };
        let before = read(fields[0], fields[2])?;
        let after = read(fields[1], fields[3])?;
        if let Some((inventory, policy)) = &mut portable {
            inventory.add(*policy, path, before.as_deref(), after.as_deref())?;
        }
        let size = before
            .as_ref()
            .map_or(0, Vec::len)
            .max(after.as_ref().map_or(0, Vec::len));
        total += size;
        ensure!(
            total <= crate::snapshot::SNAPSHOT_LIMIT as usize,
            "Reduce the change to 100 MiB per commit and overall, counting the larger version of each file."
        );
        let binary = before
            .iter()
            .chain(&after)
            .any(|b| b.contains(&0) || std::str::from_utf8(b).is_err());
        let status = match fields[4] {
            "A" => "added",
            "D" => "deleted",
            "M" => "modified",
            _ => bail!("Unsupported file change."),
        };
        files.push(json!({"path":path,"status":status,"bytes":size,"old_mode":before.as_ref().map(|_|fields[0]),
            "new_mode":after.as_ref().map(|_|fields[1]),"binary":binary,"hash":after.as_deref().map(digest),
            "detail":format!("{} bytes before, {} after. Review the saved changes.",before.as_ref().map_or(0,Vec::len),after.as_ref().map_or(0,Vec::len))}));
    }
    Ok(files)
}

impl Local {
    pub(super) fn unchanged(&self, app: &Application, target: &Request) -> Result<bool> {
        let now = read(app, target, self.confirmation.as_deref())?;
        Ok(now.confirmation == self.confirmation && now.key == self.key)
    }

    pub fn source(&self) -> &str {
        self.input
            .as_ref()
            .map_or(&self.base, |input| &input.parent)
    }

    pub fn check_input(&self, client: &Transport, target: &str) -> Result<()> {
        if let Some(input) = &self.input {
            for version in &input.files {
                let path = &version.edit.path;
                ensure!(client.git.run(&client.root,&["ls-tree","-z",&input.commit,"--",path])?
                    == client.git.run(&client.root,&["ls-tree","-z",target,"--",path])?,
                    "The remote target must contain every selected version, mode and deletion. Commit them independently on the target and refresh.");
            }
        }
        Ok(())
    }
}

pub(super) fn inventory(
    client: &Transport,
    local: &Local,
    remote: &github::Remote,
    combined: Option<&target::tree::Checkout>,
    observation_only: bool,
    allowed: impl Fn() -> bool,
    mut portable: Option<(&mut service::Inventory, &dyn service::Policy)>,
) -> Result<(Vec<Value>, Vec<Value>)> {
    client.fetch(&local.target, &remote.target, local.source(), &allowed)?;
    ensure!(allowed(), "Review stopped.");
    client.import(&local.repo, local.source(), &local.head)?;
    let mut commits = Vec::new();
    let mut outgoing = remote.head.is_none() || remote.head.as_ref() == Some(&local.head);
    if let Some(input) = &local.input {
        client.git.verify_commit(
            &client.root,
            &input.commit,
            &input.tree,
            &input.parent,
            round::INPUT_SUBJECT,
        )?;
        let delta = files(
            client,
            &client.root,
            &input.parent,
            &input.commit,
            &local.excluded,
            None,
        )?;
        let mut remaining = input
            .files
            .iter()
            .map(|version| (version.edit.path.as_str(), version))
            .collect::<std::collections::BTreeMap<_, _>>();
        ensure!(
            remaining.len() == input.files.len()
                && delta.iter().all(|file| {
                    let Some(v) = file["path"]
                        .as_str()
                        .and_then(|path| remaining.remove(path))
                    else {
                        return false;
                    };
                    file["status"] == v.status
                        && file["new_mode"] == json!(v.mode)
                        && (if v.mode.is_none() {
                            file["hash"].is_null() && v.bytes == 0 && v.digest == digest(b"absent")
                        } else {
                            file["hash"] == v.digest
                        })
                })
                && remaining.is_empty(),
            "The outgoing input differs from the reviewed selection."
        );
        commits.push(json!({"commit":input.commit,"parent":input.parent,"subject":round::INPUT_SUBJECT,"files":delta}));
    }
    for rev in &local.rounds {
        ensure!(allowed(), "Review stopped.");
        if portable.is_some() {
            ensure!(
                rev.manifest.baseline_snapshot_id.is_none()
                    && (1..=256).contains(&rev.manifest.entries.len())
                    && rev.manifest.total_bytes <= 4 * 1024 * 1024
                    && serde_json::to_vec(&rev.manifest)?.len() <= 262144,
                "Review the full manifest locally."
            );
        }
        let subject = "Record task changes for review";
        client
            .git
            .verify_commit(&client.root, &rev.commit, &rev.tree, &rev.parent, subject)?;
        client
            .git
            .verify_tree(&client.root, &rev.tree, &rev.manifest)?;
        let collect = portable
            .as_mut()
            .filter(|_| outgoing)
            .map(|(inventory, policy)| (&mut **inventory, *policy));
        let delta = files(
            client,
            &client.root,
            &rev.parent,
            &rev.commit,
            &local.excluded,
            collect,
        )?;
        if outgoing {
            if let Some((inventory, _)) = &mut portable {
                inventory.commit(&rev.parent, &rev.commit, subject)?;
            }
        }
        outgoing |= remote.head.as_ref() == Some(&rev.commit);
        ensure!(!delta.is_empty(), "An empty commit is not a task change.");
        commits
            .push(json!({"commit":rev.commit,"parent":rev.parent,"subject":subject,"files":delta}));
    }
    let effective = files(
        client,
        &client.root,
        &local.base,
        &local.head,
        &local.excluded,
        portable,
    )?;
    if local.input.is_some() {
        ensure!(
            !effective.is_empty(),
            "There are no worker changes to publish."
        );
    }
    if observation_only || remote.pr.as_ref().is_some_and(|pr| pr.merged.is_some()) {
        return Ok((effective, commits));
    }
    local.check_input(client, &remote.target)?;
    let common = client.git.run(
        &client.root,
        &["merge-base", "--all", &remote.target, &local.head],
    )?;
    ensure!(
        common == format!("{}\n", local.source()).as_bytes()
            || (local.input.is_some() && common == format!("{}\n", local.base).as_bytes()),
        "The target already contains task commits. Review its history."
    );
    if let Some(private) = combined {
        let tree = client.git.tree(private.repository())?;
        let changes = files(
            client,
            private.repository(),
            &remote.target,
            &tree,
            &local.excluded,
            None,
        )?;
        ensure!(!changes.is_empty(), "No combined changes to publish.");
        return Ok((changes, commits));
    }
    if local.base != remote.target {
        for file in &effective {
            let path = file["path"].as_str().context("Missing path.")?;
            ensure!(
                client
                    .git
                    .run(&client.root, &["ls-tree", &local.base, "--", path])?
                    == client
                        .git
                        .run(&client.root, &["ls-tree", &remote.target, "--", path])?,
                "The target changed a task file. Review the new base."
            );
        }
        // The remote may independently contain the selected input, or a
        // history-only advance. Other content needs an approved combination.
        let tree = |commit: &str| {
            client
                .git
                .run(&client.root, &["rev-parse", &format!("{commit}^{{tree}}")])
        };
        ensure!(
            tree(&local.base)? == tree(&remote.target)?,
            "Update the local target and use Review target changes on the Mac."
        );
    }
    Ok((effective, commits))
}
