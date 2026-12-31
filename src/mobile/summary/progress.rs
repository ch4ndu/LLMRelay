use super::{check_deadline, id, millis, private, Current};
use crate::workflow::{mobile, task_access};
use anyhow::Result;
use rusqlite::{Connection, Row};
use std::time::Instant;

#[derive(Default)]
pub(super) struct Evidence {
    pub progress_at: Option<i64>,
    pub progress: Option<String>,
    pub change: Option<(i64, String)>,
}

impl Evidence {
    fn record_at(&mut self, at: i64, label: &str) {
        if self
            .change
            .as_ref()
            .is_none_or(|(previous, _)| at >= *previous)
        {
            self.change = Some((at, label.into()));
        }
    }

    fn record(&mut self, at: Option<&str>, label: &str) -> Result<()> {
        if let Some(at) = at {
            self.record_at(millis(at)?, label);
        }
        Ok(())
    }
}

pub(super) fn read(
    db: &Connection,
    row: &Row<'_>,
    current: &Current,
    watch_at: Option<i64>,
    start: Instant,
) -> Result<Evidence> {
    let mut result = Evidence::default();
    if let Some(attempt) = &current.attempt.id {
        let mut latest = match row.get::<_, Option<String>>("recorded_at")? {
            Some(at) => Some((at, row.get("recorded_event")?)),
            None => None,
        };
        if row.get::<_, bool>("possible_report")? {
            check_deadline(start)?;
            latest = mobile::with_progress_reports(db, attempt, latest)?;
            check_deadline(start)?;
        }
        if let Some((at, event)) = latest {
            let at = millis(&at)?;
            if id(&event)
                && !private(&event)
                && event
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            {
                result.progress = Some(event);
            }
            result.progress_at = Some(at);
            let label = result.progress.as_deref().unwrap_or("Task updated");
            result.change = Some((at, label.into()));
        }
        let accepted: Option<String> = row.get("human_acceptance_at")?;
        result.record(accepted.as_deref(), "Result accepted")?;
        if accepted.is_none() && current.lifecycle == "done" {
            let at = task_access::accepted_locally_at(db, attempt)?;
            result.record(at.as_deref(), "Accepted locally")?;
        }
        if let Some(access) = &current.access {
            // Only a refusal carries a decision time while the result still waits.
            result.record(access.decided_at.as_deref(), "Local acceptance declined")?;
        }
    } else {
        result.record(
            row.get::<_, Option<String>>("decided_at")?.as_deref(),
            "your_decision",
        )?;
    }
    if current.lifecycle == "ready" {
        result.record(
            row.get::<_, Option<String>>("ready_at")?.as_deref(),
            "Task queued",
        )?;
    }
    if !current.ended() {
        if let Some(recovery) = &current.recovery {
            result.record_at(millis(&recovery.latest)?, "Recovery needed");
        }
        if let Some(at) = watch_at {
            result.record_at(at, "Watch needed on the Mac");
        }
        if let Some(request) = current.permission.as_ref().filter(|_| current.active()) {
            result.record_at(millis(&request.latest)?, "Tool permission requested");
        }
    }
    if let Some(phase) = &current.ending {
        let label = match phase.as_str() {
            "ended" => "Task ended",
            "held" => "Ending needs attention",
            _ => "Ending requested",
        };
        match row.get::<_, Option<String>>("end_at")? {
            Some(at) => result.record_at(millis(&at)?, label),
            // Older evidence would misdate the current phase.
            None => result.change = None,
        }
    }
    Ok(result)
}
