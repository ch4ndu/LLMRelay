use super::*;
use journal::Record;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Rule {
    Continuation,
    Replacement,
}

impl Rule {
    fn allows(self, rework: &Record, prior: &Record, retried: bool) -> bool {
        let same_source = prior.instance == rework.instance
            && prior.pr_id == rework.pr_id
            && prior.published == rework.published;
        let same_repository = prior.repository_identity == rework.repository_identity;
        match self {
            // Each request keeps its own observed target and PR text. Older open
            // receipts can predate the saved repository identity.
            Self::Continuation => {
                same_source
                    && (same_repository
                        || (prior.state == "open" && prior.repository_identity.is_none()))
            }
            Self::Replacement => {
                !retried
                    || (same_source
                        && same_repository
                        && rework.repository_identity.is_some()
                        && prior.target_head == rework.target_head
                        && prior.text_hash == rework.text_hash)
            }
        }
    }
}

/// Receipts before `rework`, newest first, ending at the confirmed open pull request.
pub(super) fn trace(
    db: &Connection,
    rework: &Record,
    current: &str,
    rule: Rule,
    mut earlier: impl FnMut() -> Result<Option<Record>>,
) -> Result<Option<Vec<Record>>> {
    let mut history: Vec<Record> = Vec::new();
    while let Some(prior) = earlier()? {
        // Sequence is global. The prior ID identifies the adjacent request for this task.
        let next = history.last().unwrap_or(rework);
        let retried = !history.is_empty() || prior.state != "open";
        if next.prior.as_ref() != Some(&prior.id)
            || prior.sequence >= next.sequence
            || !prior.precedes(db, next, current)?
            || !rule.allows(rework, &prior, retried)
        {
            return Ok(None);
        }
        let opened = match (prior.state.as_str(), prior.action.as_str()) {
            ("open", "create" | "open" | "update" | "refresh" | "merge") => true,
            ("failed", "rework") if no_local_effect(db, &prior)? => false,
            // Staging the adjacent child required a fresh check of the open PR.
            ("failed", "merge")
                if rule == Rule::Continuation
                    && history.is_empty()
                    && no_local_effect(db, &prior)? =>
            {
                false
            }
            // An accepted revision without file changes keeps the published head.
            ("rework", "rework") if rule == Rule::Continuation => false,
            _ => return Ok(None),
        };
        history.push(prior);
        if opened {
            return Ok(Some(history));
        }
    }
    Ok(None)
}

pub(super) fn children(db: &Connection, parent: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT count(*) FROM attempts WHERE parent_attempt_id=?1",
        [parent],
        |row| row.get(0),
    )?)
}

pub(super) fn refused_merge(record: &Record) -> bool {
    record.state == "failed" && record.action == "merge"
}

fn no_local_effect(db: &Connection, failed: &Record) -> Result<bool> {
    Ok(failed.integration.is_none()
        && failed.combined.is_none()
        && failed.hook_session.is_none()
        && failed.unpublished_target.is_none()
        && failed.recovered_create.is_none()
        && db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM rework_intents WHERE operation_id=?1)
             AND NOT EXISTS(SELECT 1 FROM operation_receipts WHERE operation_id=?1
                AND (operation_kind!='pull_request_v5' OR actor_key!=?2))",
            params![failed.id, failed.target.task_id],
            |row| row.get::<_, bool>(0),
        )?)
}

fn receipts(db: &Connection) -> Result<rusqlite::Statement<'_>> {
    Ok(db.prepare(
        "SELECT operation_id,request_hash,result_json FROM operation_receipts
         WHERE actor_key=?1 AND operation_kind='pull_request_v5'
         ORDER BY json_extract(result_json,'$.sequence') DESC",
    )?)
}

fn next_receipt(rows: &mut rusqlite::Rows<'_>, task: &str) -> Result<Option<Record>> {
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let (id, request, raw): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
    Ok(serde_json::from_str::<Record>(&raw)
        .ok()
        .filter(|r| r.id == id && r.request == request && r.target.task_id == task)
        .filter(Record::structurally_valid))
}

// The caller has just observed the original PR open at this accepted head.
pub(super) fn can_request_changes(
    db: &Connection,
    latest: &Record,
    target: &Request,
    local: &preview::Local,
) -> Result<bool> {
    let task = target.task_id.as_str();
    let mut statement = receipts(db)?;
    let mut rows = statement.query([task])?;
    let Some(mut saved) = next_receipt(&mut rows, task)?.filter(|r| r.id == latest.id) else {
        return Ok(false);
    };
    // Submission confirms this refusal as open before it stages a child.
    if refused_merge(&saved) && no_local_effect(db, &saved)? {
        saved.state = "open".into();
    }
    let request = Record {
        id: String::new(),
        prior: Some(saved.id.clone()),
        sequence: saved.sequence + 1,
        target: target.clone(),
        generation: local.generation.clone(),
        head: local.head.clone(),
        repository_identity: Some(local.repo.identity.clone()),
        action: "rework".into(),
        state: "rework".into(),
        ..saved.clone()
    };
    let mut saved = Some(saved);
    let history = trace(
        db,
        &request,
        &target.attempt_id,
        Rule::Continuation,
        || match saved.take() {
            Some(record) => Ok(Some(record)),
            None => next_receipt(&mut rows, task),
        },
    )?;
    Ok(history.is_some() && children(db, &target.attempt_id)? == 0)
}

fn continuation(
    db: &Connection,
    rework: &Record,
    rows: &mut rusqlite::Rows<'_>,
) -> Result<Option<Vec<Record>>> {
    let task = rework.target.task_id.as_str();
    if rework.action != "rework"
        || rework.state != "rework"
        || rework.published.as_ref() != Some(&rework.head)
        || rework.number.is_none()
        || rework.pr_id.is_none()
        || rework.pr_node.is_none()
        || rework.integration.is_some()
        || !target_ok(&rework.target)
        || !reconcile::staged_rework(db, rework)?
        || children(db, &rework.target.attempt_id)? != 1
        || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_branch_owners o JOIN attempts a ON a.id=o.attempt_id
             JOIN tasks t ON t.id=a.task_id AND t.id=o.task_id JOIN projects p ON p.id=t.project_id
             WHERE a.id=?1 AND t.id=?2 AND p.id=?3 AND o.state='owned' AND o.generation=?4
               AND o.branch=?5 AND o.head=?6 AND a.base_revision=?7 AND a.candidate_hash=?8
               AND (?9 IS NULL OR p.repository_identity=?9))",
            params![
                rework.target.attempt_id,
                task,
                rework.target.project_id,
                rework.generation,
                rework.branch,
                rework.head,
                rework.base,
                rework.target.candidate_hash,
                rework.repository_identity
            ],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    trace(
        db,
        rework,
        &rework.target.attempt_id,
        Rule::Continuation,
        || next_receipt(rows, task),
    )
}

// The staging transaction checks this before the request has its own receipt.
pub(super) fn can_continue(db: &Connection, rework: &Record) -> Result<bool> {
    let mut statement = receipts(db)?;
    let mut rows = statement.query([&rework.target.task_id])?;
    Ok(continuation(db, rework, &mut rows)?.is_some())
}

// Projection cannot read journal files. Publication, startup and recovery
// reconcile them before a receipt settles.
pub(crate) fn settled_rework(
    db: &Connection,
    task: &str,
    operation: &str,
) -> Result<Option<String>> {
    let mut statement = receipts(db)?;
    let mut rows = statement.query([task])?;
    let Some(rework) = next_receipt(&mut rows, task)?.filter(|r| r.id == operation) else {
        return Ok(None);
    };
    continuation(db, &rework, &mut rows)?
        .map(|history| json_hash(&(&rework, &history)))
        .transpose()
}
