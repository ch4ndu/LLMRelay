use super::*;

mod local;
#[cfg(test)]
mod tests;

pub(super) fn installed(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='target_operations')",
        [],
        |r| r.get(0),
    )?)
}

// Never follow a replacement on behalf of a dependent. A later attempt on the
// chosen successor must inherit the exact workspace that received the replay.
pub(super) fn current_owner(db: &Connection, task: &str, attempt: &str) -> Result<bool> {
    if !installed(db)? {
        return Ok(true);
    }
    if !crate::workflow::progression::can_spend(db, attempt)? {
        return Ok(false);
    }
    if !target::gate::inherited::linked(db, attempt)? {
        return Ok(true);
    }
    if !crate::scheduler::run_controls::sources_parked(db, task)? {
        return Ok(false);
    }
    Ok(db.query_row(
        "WITH RECURSIVE owners(id) AS (
           SELECT ?1 UNION SELECT parent.attempt_id FROM owners x
           JOIN task_branch_owners o ON o.attempt_id=x.id
           JOIN task_branch_owners parent ON parent.attempt_id=o.parent AND parent.state='retained'
             AND parent.task_id=o.task_id AND parent.branch=o.branch)
         SELECT EXISTS(SELECT 1 FROM attempts a JOIN target_links l ON l.successor_task_id=a.task_id
           JOIN target_materializations m ON m.link_id=l.link_id AND m.attempt_id=l.consumed_attempt_id
           JOIN target_parking_sources b ON b.link_id=l.link_id AND b.target_oid=a.base_revision
           JOIN task_branch_owners o ON o.attempt_id=m.attempt_id AND o.workspace_id=m.workspace_id
           JOIN task_workspace_plans q ON q.task_id=a.task_id AND q.branch=b.target_branch
           WHERE a.id=?1 AND a.task_id=?2 AND l.disposition='consumed' AND o.task_id=a.task_id
             AND m.attempt_id IN (SELECT id FROM owners) AND m.result_json IS NOT NULL
             AND b.head!=(SELECT head FROM task_branch_owners WHERE attempt_id=a.id))",
        params![attempt, task],
        |r| r.get(0),
    )?)
}

pub(crate) fn required(db: &Connection, task: &str) -> Result<bool> {
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    Ok(db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM task_dependencies d JOIN attempts a
        ON a.task_id=d.depends_on_task_id JOIN snapshots s ON s.id=a.accepted_snapshot_id
        WHERE d.task_id=?1 AND {accepted} AND (
            EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=a.id)
            OR EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=a.id)
            OR EXISTS(SELECT 1 FROM delivery_workspaces g WHERE g.workspace_id=s.workspace_id)
            OR EXISTS(SELECT 1 FROM task_workspace_plans p WHERE p.task_id=a.task_id AND p.reserved_base IS NOT NULL)
            OR EXISTS(SELECT 1 FROM operation_receipts r WHERE r.operation_kind IN
                ('pull_request_v5','taskdeck_delivery_v5','taskdeck_delivery_pending')
                AND json_extract(r.result_json,'$.target.snapshot_id')=s.id)))"),[task],|r|r.get(0))?)
}

pub(super) fn blob(repo: &RepositoryInfo, commit: &str, path: &str) -> Result<Option<Vec<u8>>> {
    ensure!(
        safe_path(path) && commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "Review the selected commit and file names."
    );
    let Some(row) = workspace::tree_entry(repo, commit, path)? else {
        return Ok(None);
    };
    let (fields, found) = row.split_once('\t').context("Unknown committed path.")?;
    ensure!(
        found == path && fields.starts_with("100644 blob "),
        "File type or mode changed."
    );
    let bytes = workspace::committed_files_within(&repo.root, commit, &[path], 1024 * 1024 + 512)?
        .and_then(|mut blobs| blobs.pop())
        .flatten()
        .context("Missing or oversized committed file.")?;
    Ok(Some(bytes))
}

// One contiguous edit with three unchanged lines on either side. Both literal
// substitutions must be unique at their original line, including context.
fn disjoint(old: &[u8], new: &[u8], current: &[u8]) -> bool {
    if [old, new, current]
        .iter()
        .any(|v| v.len() > 512 * 1024 || v.contains(&0) || std::str::from_utf8(v).is_err())
    {
        return false;
    }
    fn lines(data: &[u8]) -> Vec<&[u8]> {
        data.split_inclusive(|b| *b == b'\n').collect()
    }
    let (a, b, c) = (lines(old), lines(new), lines(current));
    if a.len() != b.len() || b.len() != c.len() || a.len() > 8192 {
        return false;
    }
    let Some(start) = a.iter().zip(&b).position(|(x, y)| x != y) else {
        return false;
    };
    let Some(last) = a.iter().zip(&b).rposition(|(x, y)| x != y) else {
        return false;
    };
    if start < 3
        || last + 3 >= a.len()
        || last - start > 64
        || (start..=last).any(|i| a[i] == b[i] || b[i].iter().all(u8::is_ascii_whitespace))
    {
        return false;
    }
    let range = start - 3..last + 4;
    let unique = |v: &[&[u8]], sample: &[&[u8]]| {
        v.windows(sample.len())
            .enumerate()
            .filter(|(_, window)| *window == sample)
            .map(|(i, _)| i)
            .eq(std::iter::once(range.start))
    };
    if !unique(&b, &b[range.clone()]) || !unique(&c, &b[range.clone()]) {
        return false;
    }
    let mut reverse = c.clone();
    reverse[range.clone()].copy_from_slice(&a[range.clone()]);
    if !unique(&reverse, &a[range.clone()]) || reverse == c {
        return false;
    }
    reverse[range.clone()].copy_from_slice(&b[range]);
    reverse == c
}

pub(super) fn current_merge(db: &Connection, record: &journal::Record) -> Result<bool> {
    if !current_owner(db, &record.target.task_id, &record.target.attempt_id)? {
        return Ok(false);
    }
    match &record.combined {
        Some(proof) => {
            Ok(proof.matches(record) && target::integration::qualified(db, &proof.point)?)
        }
        None => Ok(true),
    }
}

pub(super) fn merged(db: &Connection, snapshot: &str) -> Result<Option<journal::Record>> {
    let accepted = crate::workflow::task_access::accepted_result(db)?.accepted;
    let raw:Option<String>=db.query_row(&format!("SELECT r.result_json FROM operation_receipts r
        JOIN tasks t ON t.id=r.actor_key JOIN attempts a ON a.task_id=t.id
        JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id
        JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='complete'
        JOIN projects p ON p.id=t.project_id AND p.repository_identity=c.repository_identity
        JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.workspace_id=s.workspace_id
          AND o.generation=json_extract(r.result_json,'$.generation') AND o.head=s.candidate_head AND o.state='owned'
        WHERE r.operation_kind='pull_request_v5' AND s.id=?1 AND a.status='done' AND s.complete=1
        AND t.lifecycle='done' AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM pending_publications WHERE task_id=t.id)
        AND NOT EXISTS(SELECT 1 FROM attempts newer WHERE newer.task_id=t.id AND newer.rowid>a.rowid)
        AND {accepted} AND s.manifest_hash=a.candidate_hash
        AND json_extract(r.result_json,'$.state')='merged' AND json_extract(r.result_json,'$.id')=r.operation_id
        AND json_extract(r.result_json,'$.target.snapshot_id')=s.id AND json_extract(r.result_json,'$.target.attempt_id')=a.id
        AND json_extract(r.result_json,'$.target.task_id')=t.id AND json_extract(r.result_json,'$.target.project_id')=p.id
        AND json_extract(r.result_json,'$.target.candidate_hash')=a.candidate_hash
        AND json_extract(r.result_json,'$.head')=s.candidate_head AND json_extract(r.result_json,'$.base')=a.base_revision"),
        [snapshot],|r|r.get(0)).optional()?;
    let Some(raw) = raw else { return Ok(None) };
    let r: journal::Record = serde_json::from_str(&raw)?;
    if !current_merge(db, &r)? {
        return Ok(None);
    }
    workspace::cleanup::require_merge_history(db, &r.target.task_id, &r.generation)?;
    ensure!(
        r.integration.as_ref().is_some_and(|i| i.valid(&r))
            && journal::matches_saved(db, &r)?
            && r.selected_input == workspace::reservation::input(db, &r.target.task_id)?,
        "Restore the independent merge record before using this result."
    );
    Ok(Some(r))
}

pub(crate) fn recorded(db: &Connection, snapshot: &str) -> Result<bool> {
    Ok(remote_recorded(db, snapshot)? || local::accepted(db, snapshot)?.is_some())
}

pub(crate) fn remote_recorded(db: &Connection, snapshot: &str) -> Result<bool> {
    Ok(merged(db, snapshot)?.is_some())
}

pub(crate) struct LocalIntegration {
    pub branch: String,
    pub commit: String,
}

pub(crate) fn local_integration(
    db: &Connection,
    snapshot: &str,
) -> Result<Option<LocalIntegration>> {
    Ok(
        local::projected(db, snapshot)?.map(|record| LocalIntegration {
            branch: record.point().target.branch.clone(),
            commit: record.proof().commit.clone(),
        }),
    )
}

pub(crate) fn local_binding(db: &Connection, task: &str) -> Result<Option<String>> {
    match local::scope(db, task)? {
        Some(scope) => target::integration::cleanup_binding(db, &scope),
        None => Ok(None),
    }
}

// Called on the cleanup reader before retirement and again at removal.
pub(crate) fn verify_cleanup(db: &Connection, task: &str, repo: &RepositoryInfo) -> Result<()> {
    let snapshot: String = db.query_row(
        "SELECT a.accepted_snapshot_id FROM attempts a JOIN task_branch_owners o ON o.attempt_id=a.id
         WHERE a.task_id=?1 AND o.state='owned'",
        [task],
        |r| r.get(0),
    )?;
    if let Some(remote) = merged(db, &snapshot)? {
        if let Some(combined) = remote.combined {
            let proof = remote
                .integration
                .context("Restore the verified pull request.")?;
            local::verify(db, repo, &combined.point, &proof, None)?;
        }
    } else {
        let record =
            local::accepted(db, &snapshot)?.context("Review the local integration first.")?;
        local::verify(db, repo, record.point(), record.proof(), None)?;
    }
    Ok(())
}

pub(super) fn integrated(
    repo: &RepositoryInfo,
    proof: &merge::Integration,
    base: &str,
) -> Result<()> {
    ensure!(
        oid(base)
            && workspace::is_ancestor(repo, &proof.commit, base)
                .context("Update the selected local branch to include the verified merge.")?,
        "Update the selected local branch to include the verified merge."
    );
    for effect in &proof.effects {
        let path = &effect.path;
        let present = workspace::tree_entry(repo, base, path)?;
        if present
            == effect
                .after
                .as_ref()
                .map(|value| format!("{value}\t{path}"))
        {
            continue;
        }
        ensure!(
            matches!((blob(repo,&proof.parent,path)?,blob(repo,&proof.commit,path)?,blob(repo,base,path)?),
            (Some(a),Some(b),Some(c)) if disjoint(&a,&b,&c)),
            "The merged change moved, changed or was reverted. Review the selected branch."
        );
    }
    Ok(())
}

pub(crate) fn verified(
    db: &Connection,
    repo: &RepositoryInfo,
    snapshot: &str,
    hash: &str,
    base: &str,
) -> Result<Option<Vec<String>>> {
    if let Some(r) = merged(db, snapshot)? {
        ensure!(
            r.target.candidate_hash == hash
                && r.registration
                    == json_hash(&(&repo.identity, workspace::checkout_identity(repo)?))?,
            "Review the original repository and merged result."
        );
        let proof = r.integration.context("Missing merge evidence.")?;
        if let Some(combined) = &r.combined {
            local::verify(db, repo, &combined.point, &proof, Some(base))?;
        } else {
            integrated(repo, &proof, base)?;
        }
        return Ok(Some(proof.effects.into_iter().map(|e| e.path).collect()));
    }
    if let Some(local) = local::accepted(db, snapshot)? {
        ensure!(
            local.point().source.candidate_hash == hash,
            "Review the accepted result for this dependency."
        );
        local::verify(db, repo, local.point(), local.proof(), Some(base))?;
        let paths = local
            .proof()
            .effects
            .iter()
            .map(|e| e.path.clone())
            .collect();
        return Ok(Some(paths));
    }
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshots s WHERE s.id=?1 AND (
        EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=s.attempt_id)
        OR EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=s.attempt_id)))",
            [snapshot],
            |r| r.get::<_, bool>(0)
        )?,
        "Record local integration or confirm the merged pull request for this dependency."
    );
    ensure!(!db.query_row("SELECT EXISTS(SELECT 1 FROM snapshots s JOIN attempts a ON a.id=s.attempt_id
        WHERE s.id=?1 AND (EXISTS(SELECT 1 FROM delivery_workspaces g WHERE g.workspace_id=s.workspace_id)
        OR EXISTS(SELECT 1 FROM task_workspace_plans p WHERE p.task_id=a.task_id AND p.reserved_base IS NOT NULL)
        OR EXISTS(SELECT 1 FROM operation_receipts r WHERE r.operation_kind IN
            ('pull_request_v5','taskdeck_delivery_v5','taskdeck_delivery_pending')
            AND json_extract(r.result_json,'$.target.snapshot_id')=s.id)))",
        [snapshot],|r|r.get::<_,bool>(0))?, "Confirm integration of the accepted dependency first.");
    Ok(None)
}

pub(crate) fn lesson(db: &Connection, target: &Request) -> Result<Option<Option<String>>> {
    Ok(merged(db, &target.snapshot_id)?
        .filter(|r| r.target == *target)
        .map(|r| Some(r.id)))
}
