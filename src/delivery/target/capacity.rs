use super::model::{Allowance, Grant, Quote, Rounds};
use crate::workflow::progression;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    Revision,
    ScopeChange,
    // A linked draft starts in planning even when its file scope is unchanged.
    LinkedTask,
}

impl Quote {
    pub(crate) fn missing(&self) -> Rounds<i64> {
        Rounds {
            plan: self.rounds.plan.missing,
            code: self.rounds.code.missing,
            final_review: self.rounds.final_review.missing,
        }
    }
}

fn allowance(
    db: &Connection,
    task: &str,
    attempt: &str,
    kind: &str,
    needed: i64,
) -> Result<Allowance> {
    let (initial_left, extension_left, spent, reserved) = db.query_row(
        "SELECT COALESCE(b.initial_left,0),COALESCE(b.extension_left,0),
                COALESCE(SUM(c.spent),0)+COALESCE(h.spent,0),
                COALESCE(SUM(c.reserved),0)+COALESCE(h.reserved,0)
         FROM attempts a LEFT JOIN trip_review_calls c ON c.attempt_id=a.id AND c.review_kind=?3
         LEFT JOIN trip_review_balances b ON b.attempt_id=?2 AND b.review_kind=?3
         LEFT JOIN target_links l ON l.successor_task_id=a.task_id AND l.disposition='consumed'
         LEFT JOIN target_residuals h ON h.link_id=l.link_id AND h.review_kind=?3
         WHERE a.task_id=?1 GROUP BY a.task_id",
        params![task, attempt, kind],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    Ok(Allowance {
        initial_left,
        extension_left,
        spent,
        reserved,
        needed,
        missing: (needed - initial_left - extension_left).max(0),
    })
}

fn snapshot(db: &Connection, proposal: &str, next: Next) -> Result<Quote> {
    let (task, attempt, version, delivery_cap, spent, reserved, extra_repairs) = db
        .query_row(
            "SELECT p.task_id,p.attempt_id,p.live_version,l.delivery_cap,u.spent,u.reserved,
                COALESCE(l.extra_repairs,0)
         FROM target_bound_sources p JOIN target_latest_comparisons c
           ON c.operation_id=p.proposal_id AND c.state='applied'
         JOIN trip_review_usage u ON u.task_id=p.task_id
         LEFT JOIN trip_review_limits l ON l.task_id=p.task_id
         WHERE p.proposal_id=?1 AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings
             WHERE attempt_id=p.attempt_id AND family='single_agent')
           AND NOT EXISTS(SELECT 1 FROM target_links WHERE source_task_id=p.task_id
             AND disposition!='retired' AND (proposal_id!=?1 OR disposition!='held'))",
            [proposal],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?
        .context("Refresh the target comparison for the current task.")?;
    let rounds = Rounds {
        plan: allowance(
            db,
            &task,
            &attempt,
            "plan",
            i64::from(next != Next::Revision),
        )?,
        code: allowance(db, &task, &attempt, "code", 1)?,
        final_review: allowance(db, &task, &attempt, "final", 1)?,
    };
    Ok(Quote {
        proposal_id: proposal.to_owned(),
        version,
        rounds,
        delivery_cap,
        spent,
        reserved,
        missing_total: 0,
        used_repairs: progression::used_repairs(db, &task)?,
        extra_repairs,
    })
}

fn priced(db: &Connection, mut quote: Quote) -> Result<Quote> {
    let mut statement = db.prepare(
        "SELECT g.plan,g.code,g.final_review,g.delivery_cap FROM target_grants g
         JOIN target_operations o ON o.operation_id=g.operation_id
         WHERE g.proposal_id=?1 AND g.disposition IN ('proposed','linked')
         ORDER BY o.sequence",
    )?;
    let mut rows = statement.query([&quote.proposal_id])?;
    while let Some(row) = rows.next()? {
        let rounds = &mut quote.rounds;
        for (i, a) in [&mut rounds.plan, &mut rounds.code, &mut rounds.final_review]
            .into_iter()
            .enumerate()
        {
            let added = row.get::<_, i64>(i)?;
            a.extension_left = a
                .extension_left
                .checked_add(added)
                .context("Choose fewer review rounds.")?;
            a.missing = (a.missing - added).max(0);
        }
        if let Some(cap) = row.get(3)? {
            quote.delivery_cap = Some(cap);
        }
    }
    let needed =
        quote.rounds.plan.needed + quote.rounds.code.needed + quote.rounds.final_review.needed;
    quote.missing_total = quote.delivery_cap.map_or(0, |cap| {
        (quote.spent + quote.reserved + needed - cap).max(0)
    });
    Ok(quote)
}

// The caller verifies physical tips and the scope decision. A quote remains
// readable during recovery even though the handoff cannot proceed.
pub(crate) fn quote(db: &Connection, proposal: &str, next: Next) -> Result<Option<Quote>> {
    if !super::installed(db)? || !progression::installed(db)? {
        return Ok(None);
    }
    priced(db, snapshot(db, proposal, next)?).map(Some)
}

fn authorize(
    tx: &Transaction<'_>,
    operation: &str,
    action: &str,
    expected: &Quote,
    next: Next,
) -> Result<Quote> {
    let raw = snapshot(tx, &expected.proposal_id, next)?;
    ensure!(
        expected.version < i64::MAX && priced(tx, raw.clone())? == *expected,
        "Review capacity changed. Refresh the comparison."
    );
    let valid: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_operations o JOIN target_proposals p
            ON p.proposal_id=o.proposal_id AND p.task_id=o.task_id AND p.attempt_id=o.attempt_id
         WHERE o.operation_id=?1 AND o.action=?2 AND o.proposal_id=?3
           AND o.state='pending' AND o.task_version=?4
           AND NOT EXISTS(SELECT 1 FROM target_links l LEFT JOIN tasks child ON child.id=l.successor_task_id
             JOIN target_operations op ON op.operation_id=l.link_id
             WHERE l.proposal_id=p.proposal_id AND l.disposition='held'
               AND (op.state!='applied' OR NOT EXISTS(
                     SELECT 1 FROM target_link_versions v WHERE v.link_id=l.link_id AND v.unused)
                 OR child.lifecycle!='backlog' OR child.archived_at IS NOT NULL))
           AND NOT EXISTS(SELECT 1 FROM target_grants g JOIN target_operations prior
             ON prior.operation_id=g.operation_id WHERE g.proposal_id=p.proposal_id
             AND g.disposition IN ('proposed','linked') AND prior.state!='applied'))",
        params![operation, action, expected.proposal_id, expected.version],
        |r| r.get(0),
    )?;
    ensure!(
        valid,
        "Check the saved request before changing review capacity."
    );
    Ok(raw)
}

// The service owns request-hash matching, replay and the applied receipt in
// this same transaction. No workspace, queue or role state changes here.
pub(crate) fn grant(
    tx: &Transaction<'_>,
    operation: &str,
    expected: &Quote,
    next: Next,
    grant: Grant,
) -> Result<Quote> {
    let (action, add, limit) = match grant {
        Grant::Add(add) => {
            let missing = expected.missing();
            ensure!(
                add != Rounds::default()
                    && (0..=missing.plan).contains(&add.plan)
                    && (0..=missing.code).contains(&add.code)
                    && (0..=missing.final_review).contains(&add.final_review),
                "Choose only the missing review rounds."
            );
            ("grant", add, None)
        }
        Grant::SetLimit(cap) => {
            ensure!(
                cap > 0
                    && cap >= expected.spent.saturating_add(expected.reserved)
                    && expected.delivery_cap != Some(cap),
                "Choose a new limit that covers charged and reserved reviews."
            );
            ("set_limit", Rounds::default(), Some(cap))
        }
    };
    authorize(tx, operation, action, expected, next)?;
    ensure!(
        tx.execute(
            "INSERT INTO target_grants(operation_id,proposal_id,quote_version,link_id,
                 plan,code,final_review,delivery_cap,disposition)
             SELECT ?1,?2,?3,l.link_id,?4,?5,?6,?7,
                    CASE WHEN l.link_id IS NULL THEN 'proposed' ELSE 'linked' END
             FROM target_proposals p LEFT JOIN target_links l ON l.proposal_id=p.proposal_id
               AND l.disposition='held' WHERE p.proposal_id=?2",
            params![operation, expected.proposal_id, expected.version, add.plan, add.code,
                    add.final_review, limit],
        )? == 1 && tx.execute(
            "UPDATE tasks SET version=version+1,updated_at=(SELECT created_at FROM target_operations
                WHERE operation_id=?1) WHERE id=(SELECT task_id FROM target_operations
                WHERE operation_id=?1) AND version=?2",
            params![operation, expected.version],
        )? == 1,
        "Capacity changed. Refresh the task."
    );
    priced(tx, snapshot(tx, &expected.proposal_id, next)?)
}

fn settled(db: &Connection, proposal: &str) -> Result<()> {
    let blocked: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_proposals p JOIN attempts a ON a.task_id=p.task_id
         WHERE p.proposal_id=?1 AND (
            EXISTS(SELECT 1 FROM trip_unsettled_reviews r WHERE r.attempt_id=a.id)
            OR EXISTS(SELECT 1 FROM resume_invocations i JOIN sessions s ON s.id=i.session_id
              JOIN role_generations g ON g.id=s.role_generation_id WHERE g.attempt_id=a.id
              AND i.state NOT IN ('exited','proven_nondelivery')
              AND NOT (i.state IN ('delivery_unknown','proven_nondelivery_cleanup_unknown')
                AND EXISTS(SELECT 1 FROM recovery_records rc WHERE rc.session_id=s.id
                  AND rc.state='resolved_quiescent' AND rc.resolved_at>=i.updated_at)))))",
        [proposal],
        |r| r.get(0),
    )?;
    ensure!(
        !blocked,
        "Settle outstanding reviews and resumes before linking work."
    );
    Ok(())
}

// Insert before settle_places. The caller must verify parking and finish
// the link receipt before committing the same immediate transaction.
pub(crate) fn link(
    tx: &Transaction<'_>,
    operation: &str,
    expected: &Quote,
    next: Next,
    successor: &str,
    version: i64,
) -> Result<()> {
    let raw = authorize(tx, operation, "link", expected, next)?;
    settled(tx, &raw.proposal_id)?;
    ensure!(
        raw.reserved == 0
            && tx.execute(
                "INSERT INTO target_links(link_id,proposal_id,root_task_id,source_task_id,
                 successor_task_id,successor_version,disposition,spent,reserved,delivery_cap,
                 used_repairs,extra_repairs)
             SELECT ?1,p.proposal_id,COALESCE(l.root_task_id,p.task_id),p.task_id,?3,?4,
                    'held',?5,0,?6,?7,?8 FROM target_proposals p
             LEFT JOIN target_links l ON l.successor_task_id=p.task_id AND l.disposition='consumed'
             JOIN tasks t ON t.id=?3 AND t.lifecycle='backlog' AND t.archived_at IS NULL
             WHERE p.proposal_id=?2",
                params![
                    operation,
                    raw.proposal_id,
                    successor,
                    version,
                    raw.spent,
                    raw.delivery_cap,
                    raw.used_repairs,
                    raw.extra_repairs
                ],
            )? == 1,
        "Review the unused successor draft and outstanding reservations."
    );
    for (kind, a) in [
        ("plan", raw.rounds.plan),
        ("code", raw.rounds.code),
        ("final", raw.rounds.final_review),
    ] {
        tx.execute(
            "INSERT INTO target_residuals(link_id,review_kind,initial_left,extension_left,spent,reserved)
             VALUES(?1,?2,?3,?4,?5,?6)",
            params![operation, kind, a.initial_left, a.extension_left, a.spent, a.reserved],
        )?;
    }
    tx.execute(
        "UPDATE target_grants SET disposition='linked',link_id=?1
         WHERE proposal_id=?2 AND disposition='proposed'",
        params![operation, raw.proposal_id],
    )?;
    Ok(())
}

// Ordinary Queue task advances the held draft exactly once. The scheduler
// still owns physical target checks and workspace admission before this call.
pub(crate) fn seed_link(tx: &Transaction<'_>, attempt: &str) -> Result<bool> {
    let held: Option<(String, String)> = tx
        .query_row(
            "SELECT l.link_id,l.proposal_id FROM attempts a JOIN target_links l
           ON l.successor_task_id=a.task_id WHERE a.id=?1 AND l.disposition='held'",
            [attempt],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((link, proposal)) = held else {
        return Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links l JOIN attempts a
                ON a.task_id=l.successor_task_id AND a.id=l.consumed_attempt_id
             WHERE a.id=?1 AND l.disposition='consumed'
               AND NOT EXISTS(SELECT 1 FROM target_frozen_attempts WHERE id=a.id)
               AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=a.task_id AND n.rowid>a.rowid))",
            [attempt],
            |r| r.get(0),
        )?);
    };
    ensure!(
        super::reservation_receipts(tx, &proposal, attempt)?,
        "Check the parked source and the queued task before starting."
    );
    settled(tx, &proposal)?;
    ensure!(
        tx.execute(
            "INSERT INTO review_budgets(id,attempt_id,review_kind,initial_allowance,extension_allowance)
             SELECT lower(hex(randomblob(16))),?2,r.review_kind,r.initial_left,
                r.extension_left+COALESCE(SUM(CASE r.review_kind WHEN 'plan' THEN g.plan
                  WHEN 'code' THEN g.code WHEN 'final' THEN g.final_review END),0)
             FROM target_residuals r LEFT JOIN target_grants g
               ON g.link_id=r.link_id AND g.disposition='linked'
             WHERE r.link_id=?1 AND r.reserved=0 GROUP BY r.review_kind",
            params![link, attempt],
        )? == 3,
        "The saved review allowances are incomplete."
    );
    ensure!(
        tx.execute(
            "INSERT INTO trip_review_limits(task_id,delivery_cap,extra_repairs)
             SELECT successor_task_id,COALESCE((SELECT g.delivery_cap FROM target_grants g
                 JOIN target_operations o ON o.operation_id=g.operation_id
                 WHERE g.link_id=l.link_id AND g.disposition='linked' AND g.delivery_cap IS NOT NULL
                 ORDER BY o.sequence DESC LIMIT 1),l.delivery_cap),l.extra_repairs
             FROM target_links l JOIN target_latest_comparisons c ON c.operation_id=l.proposal_id
             WHERE l.link_id=?1 AND c.state='applied' AND l.reserved=0",
            [&link],
        )? == 1,
        "Refresh the target comparison before starting."
    );
    ensure!(
        tx.execute(
            "UPDATE target_links SET disposition='consumed',consumed_attempt_id=?2
             WHERE link_id=?1 AND disposition='held'",
            params![link, attempt],
        )? == 1,
        "Check which task received the review allowances."
    );
    tx.execute(
        "UPDATE target_grants SET disposition='consumed',consumed_attempt_id=?2
         WHERE link_id=?1 AND disposition='linked'",
        params![link, attempt],
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests;
