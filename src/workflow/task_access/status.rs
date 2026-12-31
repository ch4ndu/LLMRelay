use super::acceptance::{self, LocalResult, Refusal};
use super::admission::{confirm_saved_grant, requires_grant, start_needs_person, SavedStart};
use super::terms::{has_companion, has_open_hold, Access, Grant};
use super::{LimitedAccess, PlanAuthority, WorkspaceSource};
use crate::store::Store;
use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Waiting,
    Active,
    Advancing,
    Paused,
    Blocked,
    Deciding,
    AcceptedLocally,
    Declined,
    Withdrawn,
    Expired,
}

/// Describes one limited permission. It authorizes nothing, and a person's acceptance has no status here.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Status {
    pub(crate) state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<Refusal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) decided_at: Option<String>,
}

impl Status {
    fn new(state: State) -> Self {
        Self {
            state,
            reason: None,
            decided_at: None,
        }
    }

    fn blocked(reason: Refusal) -> Self {
        Self {
            reason: Some(reason),
            ..Self::new(State::Blocked)
        }
    }

    /// Reads saved evidence only, so it can run for a phone without invoking Git.
    pub(crate) fn saved(db: &Connection, store: &Store, task: &str) -> Result<Option<Self>> {
        let Some(latest) = Latest::read(db, task)? else {
            return Ok(None);
        };
        if !latest.live() {
            return latest.ended(db, store);
        }
        let verified = confirmed(latest.verify(db, store).map(|()| true))?;
        Ok(Some(latest.status(db, store, verified)?))
    }

    /// A ready task's saved status and whether its start waits for a person.
    /// Both come from one saved check of the grant.
    pub(crate) fn saved_ready(
        db: &Connection,
        store: &Store,
        task: &str,
    ) -> Result<(Option<Self>, bool)> {
        let start = if requires_grant(db, task)? {
            confirm_saved_grant(db, &store.compatibility_bundles, task)
                .or_else(|error| Refusal::from_error(error).map(|_| SavedStart::Stale))?
        } else {
            SavedStart::NoGrant
        };
        let status = match Latest::read(db, task)? {
            Some(latest) if latest.live() && latest.attempt.is_none() => {
                Some(latest.status(db, store, start != SavedStart::Stale)?)
            }
            _ => Self::saved(db, store, task)?,
        };
        Ok((status, start_needs_person(db, task, start)?))
    }

    /// Tells a read that omits task access whether any of these tasks would show a permission status.
    pub(in crate::workflow) fn omitted(db: &Connection, tasks: &HashSet<&str>) -> Result<bool> {
        let mut statement = db.prepare_cached(
            "SELECT task_id FROM task_access_grants
             WHERE rowid IN (SELECT max(rowid) FROM task_access_grants GROUP BY task_id)
               AND id IN (SELECT grant_id FROM task_access_terms)",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let task: String = row.get(0)?;
            if !tasks.contains(task.as_str()) {
                continue;
            }
            if let Some(latest) = Latest::read(db, &task)? {
                if latest.displayed(db)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Expiry ends execution. Only a matching handoff can explain the review wait.
    pub(in crate::workflow) fn review(
        db: &Connection,
        store: &Store,
        task: &crate::domain::TaskDto,
        attempt: &str,
    ) -> Result<Option<Self>> {
        let Some(latest) = Latest::read(db, &task.id)? else {
            return Ok(None);
        };
        if latest.state != "expired"
            || latest.attempt.as_deref() != Some(attempt)
            || latest.current_attempt != latest.attempt
            || latest.lifecycle != "awaiting_review"
        {
            return Ok(None);
        }
        // The detailed snapshot already rechecked this pending decision in describe.
        let status = if task.task_access["status"]["state"] == json!(State::Deciding)
            && task.task_access["pending_decision"]["grant_id"] == latest.grant
        {
            Self::new(State::Deciding)
        } else {
            let Some(status) = latest.ended(db, store)? else {
                return Ok(None);
            };
            status
        };
        Ok(confirmed(latest.review_current(db, store, attempt, status.state))?.then_some(status))
    }
}

fn confirmed(evidence: Result<bool>) -> Result<bool> {
    evidence.or_else(|error| Refusal::from_error(error).map(|_| false))
}

/// Adds the status to the Mac's projection, which already inspected a live grant.
pub(super) fn describe(
    db: &Connection,
    store: &Store,
    task: &str,
    projection: &mut Value,
) -> Result<()> {
    let Some(latest) = Latest::read(db, task)? else {
        return Ok(());
    };
    let status = if latest.live() {
        Some(latest.status(db, store, projection["state"] == "active")?)
    } else {
        latest.ended(db, store)?
    };
    let Some(status) = status else {
        return Ok(());
    };
    if status.state == State::Deciding {
        if let Access::Limited(choices) = Grant::read(db, &latest.grant)?.verify(
            db,
            &store.compatibility_bundles,
            WorkspaceSource::PendingStart,
        )? {
            projection["choices"] = json!(choices);
        }
    }
    projection["status"] = json!(status);
    if latest.lifecycle == "awaiting_review"
        && LocalResult::pending(db, Some(&latest.grant))?.is_some()
    {
        projection["pending_decision"] = json!({"grant_id":latest.grant});
    }
    if let Some(reason) = status.reason {
        projection["status"]["message"] = json!(reason.to_string());
    }
    Ok(())
}

struct Latest {
    task: String,
    grant: String,
    state: String,
    attempt: Option<String>,
    lifecycle: String,
    current_attempt: Option<String>,
    paused: bool,
    recovering: bool,
    archived: bool,
}

impl Latest {
    fn read(db: &Connection, task: &str) -> Result<Option<Self>> {
        let latest = db
            .prepare_cached(
                "SELECT g.id,g.state,g.attempt_id,t.lifecycle,a.id,
                   t.attention IN ('paused','pause_requested','restart_parked','resume_failed')
                     OR coalesce(a.status='held',0),
                   EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required'),
                   t.archived_at IS NOT NULL
                 FROM tasks t JOIN task_access_grants g ON g.rowid=(SELECT rowid FROM task_access_grants
                     WHERE task_id=t.id ORDER BY rowid DESC LIMIT 1)
                 LEFT JOIN attempts a ON a.id=(SELECT id FROM attempts WHERE task_id=t.id
                     ORDER BY created_at DESC,rowid DESC LIMIT 1)
                 WHERE t.id=?1 AND a.human_acceptance_at IS NULL
                   AND (t.archived_at IS NULL OR (t.lifecycle='done' AND a.status='done'
                     AND g.state='expired' AND g.attempt_id=a.id AND g.reserved_attempt=a.id
                     AND NOT EXISTS(SELECT 1 FROM task_access_grants other
                       WHERE other.id!=g.id AND other.attempt_id=a.id)))",
            )?
            .query_row([task], |row| {
                Ok(Self {
                    task: task.to_owned(),
                    grant: row.get(0)?,
                    state: row.get(1)?,
                    attempt: row.get(2)?,
                    lifecycle: row.get(3)?,
                    current_attempt: row.get(4)?,
                    paused: row.get(5)?,
                    recovering: row.get(6)?,
                    archived: row.get(7)?,
                })
            })
            .optional()?;
        match latest {
            Some(latest) if has_companion(db, &latest.grant)? => Ok(Some(latest)),
            _ => Ok(None),
        }
    }

    fn live(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "active")
    }

    fn review_current(
        &self,
        db: &Connection,
        store: &Store,
        attempt: &str,
        state: State,
    ) -> Result<bool> {
        crate::trip::require_attempt_ready_state(db, attempt, None)?;
        let exact: bool = db.query_row(
            "SELECT count(*)=1 FROM task_access_grants g
             JOIN attempts a ON a.id=g.attempt_id AND a.task_id=g.task_id AND a.id=g.reserved_attempt
             JOIN snapshots s ON s.id=a.accepted_snapshot_id AND s.attempt_id=a.id
               AND s.kind='accepted' AND s.complete=1 AND s.manifest_hash=a.candidate_hash
             JOIN audit_events e ON e.entity_kind='attempt' AND e.entity_id=a.id
               AND e.event_code='attempt.phase.changed' AND e.actor_kind='service'
               AND json_extract(e.detail_json,'$.phase')=a.phase
             JOIN role_results r ON r.id=json_extract(e.detail_json,'$.role_result_id')
               AND r.outcome='handoff_ready' AND r.consumed_at IS NOT NULL
               AND json_extract(r.metadata_json,'$.candidate_hash')=a.candidate_hash
             JOIN role_generations m ON m.id=r.role_generation_id AND m.attempt_id=a.id AND m.role='manager'
             WHERE g.id=?1 AND a.id=?2 AND a.status='running' AND a.phase='awaiting_human_review'
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=r.id)
               AND NOT EXISTS(SELECT 1 FROM task_access_grants other
                 WHERE other.id!=g.id AND (other.attempt_id=a.id OR other.reserved_attempt=a.id))
               AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
                 AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))",
            [self.grant.as_str(), attempt],
            |row| row.get(0),
        )?;
        if !exact || crate::delivery::round::unfinished(db, attempt)? {
            return Ok(false);
        }
        // A pending decision already rechecked the grant, holds and result evidence.
        if state == State::Deciding {
            return Ok(true);
        }
        if has_open_hold(db, attempt)?
            || crate::workflow::end::blocks_attempt(db, attempt)?
            || !crate::workflow::unsettled_effects(db, attempt)?.is_empty()
            || crate::store::failure_stop_fence(db, attempt)?.is_some()
            || crate::store::provider_failure_hold_in_attempt(db, attempt)?.is_some()
        {
            return Ok(false);
        }
        let access = Grant::read(db, &self.grant)?.verify(
            db,
            &store.compatibility_bundles,
            WorkspaceSource::PendingStart,
        )?;
        Ok(match state {
            State::Expired => !access.reserves_local_review(),
            State::Declined | State::Withdrawn => access.reserves_local_review(),
            _ => false,
        })
    }

    fn status(&self, db: &Connection, store: &Store, verified: bool) -> Result<Status> {
        Ok(match (verified, &self.attempt) {
            (false, _) if self.paused || self.recovering => Status::blocked(Refusal::Hold),
            (false, _) => Status::blocked(Refusal::Permission),
            (true, None) => Status::new(State::Waiting),
            (true, Some(_)) if self.paused => Status::new(State::Paused),
            (true, Some(attempt))
                if confirmed(PlanAuthority::expected(
                    db,
                    &store.compatibility_bundles,
                    attempt,
                ))? =>
            {
                Status::new(State::Advancing)
            }
            (true, Some(_)) => Status::new(State::Active),
        })
    }

    fn verify(&self, db: &Connection, store: &Store) -> Result<()> {
        if let Some(attempt) = &self.attempt {
            ensure!(
                self.attempt == self.current_attempt
                    && LimitedAccess::read(
                        db,
                        &store.compatibility_bundles,
                        attempt,
                        WorkspaceSource::PendingStart,
                        false,
                    )?
                    .is_some(),
                Refusal::Permission
            );
            return Ok(());
        }
        confirm_saved_grant(db, &store.compatibility_bundles, &self.task)?;
        Ok(())
    }

    fn displayed(&self, db: &Connection) -> Result<bool> {
        if self.live() {
            return Ok(true);
        }
        // A returned draft or a newer attempt makes the ended permission history.
        let Some(attempt) = &self.attempt else {
            return Ok(self.lifecycle == "ready");
        };
        if self.attempt != self.current_attempt
            || matches!(self.lifecycle.as_str(), "backlog" | "ready")
        {
            return Ok(false);
        }
        Ok(!self.archived || acceptance::accepted_locally_at(db, attempt)?.is_some())
    }

    fn ended(&self, db: &Connection, store: &Store) -> Result<Option<Status>> {
        if !self.displayed(db)? {
            return Ok(None);
        }
        let Some(attempt) = &self.attempt else {
            return Ok(Some(self.ending()));
        };
        Ok(Some(match self.lifecycle.as_str() {
            "done" => match acceptance::accepted_locally_at(db, attempt)? {
                Some(at) => Status {
                    decided_at: Some(at),
                    ..Status::new(State::AcceptedLocally)
                },
                None => Status::blocked(Refusal::Unconfirmed),
            },
            "awaiting_review" => match LocalResult::pending(db, Some(&self.grant))? {
                Some(result) => match result.recheck(db, store) {
                    Ok(()) => Status::new(State::Deciding),
                    Err(error) => Status::blocked(Refusal::from_error(error)?),
                },
                None => match acceptance::declined(db, &self.grant, attempt)? {
                    Some((reason, at)) => Status {
                        state: State::Declined,
                        reason: Some(reason),
                        decided_at: Some(at),
                    },
                    None if acceptance::withdrawn(db, &self.task, &self.grant)? => {
                        Status::new(State::Withdrawn)
                    }
                    None => self.ending(),
                },
            },
            _ => self.ending(),
        }))
    }

    fn ending(&self) -> Status {
        match self.state.as_str() {
            "revoked" => Status::new(State::Withdrawn),
            "expired" => Status::new(State::Expired),
            _ => Status::blocked(Refusal::Permission),
        }
    }
}
