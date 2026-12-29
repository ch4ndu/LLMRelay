use super::{delivery, history, json_hash, unchanged_since, Local, Observation, Status, UNKNOWN};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};

mod lineage;
pub(in crate::delivery::target) mod repair;

#[derive(PartialEq, serde::Serialize)]
pub(super) enum Inspection {
    Exact(String),
    Descendant { pin: String, seals: Vec<Seal> },
    Changed,
    Diverged,
    Unknown,
}

impl Inspection {
    pub(super) fn status(&self) -> Status {
        match self {
            Self::Exact(_) | Self::Descendant { .. } => Status::Ordinary,
            Self::Changed => Status::Changed,
            Self::Diverged => Status::Diverged,
            Self::Unknown => Status::Unknown,
        }
    }
}

#[derive(PartialEq, serde::Serialize)]
pub(super) struct Seal {
    freeze: String,
    snapshot: String,
    parent: String,
    commit: String,
    tree: String,
    hash: String,
    proof: String,
    generation: Option<String>,
    started: String,
    completed: String,
}

// A comparison identifies the original seal. Only the review workflow can
// authorize a subsequent repair, including a new freeze of identical bytes.
pub(super) fn read(db: &Connection, local: &Local, selected: Option<String>) -> Result<Inspection> {
    let Some((id, saved)) = history::latest_comparison(db, &local.scope)? else {
        return Ok(Inspection::Changed);
    };
    let point = saved.point();
    let s = &point.source;
    if local.latest.as_ref() != Some(&id)
        || point.target.registration != local.registration
        || point.target.branch != local.branch
        || point.target.local != local.base
        || point.selected_input_hash != selected
        || s.task_version > local.scope.task_version
    {
        return Ok(Inspection::Changed);
    }
    let checkpoint = point.identity()?;
    let Some(created) = lineage::anchor(db, point, &id, &checkpoint)? else {
        return Ok(Inspection::Changed);
    };
    if !unchanged_since(&local.target, &created)? {
        return Ok(Inspection::Changed);
    }
    if let Some(remote) = &point.target.remote {
        if matches!(remote.target, Observation::Unknown)
            || matches!(remote.head, Observation::Unknown)
        {
            return Ok(Inspection::Unknown);
        }
        if !matches!(&remote.target, Observation::Commit(id) if id == &local.base)
            || matches!(&remote.head, Observation::Commit(id) if id != &local.head.oid || id != &s.head)
            || !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery_repositories
                 WHERE project_id=?1 AND repository=?2 AND registration=?3)",
                params![
                    local.scope.project_id,
                    remote.repository,
                    local.registration
                ],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(Inspection::Diverged);
        }
    }
    let Some(seals) = lineage::seals(db, local, s, &created)? else {
        return Ok(Inspection::Changed);
    };
    let Some(closure) = saved.closure(db, seals.len() > 1)? else {
        return Ok(Inspection::Changed);
    };
    let checkpoint = match saved.settlement() {
        Some(settlement) if settlement.turn.is_some() => json_hash(&(checkpoint, settlement))?,
        _ => checkpoint,
    };
    let anchor = (checkpoint, created, saved.retired_request());
    if seals.len() == 1 {
        return Ok(Inspection::Exact(json_hash(&(anchor, seals))?));
    }
    if s.task_version == local.scope.task_version {
        return Ok(Inspection::Changed);
    }
    let Some(authority) = repair::authority(db, s, &saved, closure, &seals)? else {
        return Ok(Inspection::Changed);
    };
    Ok(Inspection::Descendant {
        pin: json_hash(&(anchor, authority))?,
        seals,
    })
}

// Private records are read only on preflight. The transaction rechecks the
// same ordered freezes, their proof keys, authorizations and live refs.
pub(super) fn verify(db: &Connection, local: &Local) -> Result<()> {
    let Some(Inspection::Descendant { seals, .. }) = &local.inspection else {
        return Ok(());
    };
    let attempt = local.scope.attempt_id.as_deref().context(UNKNOWN)?;
    for r in seals {
        delivery::round::published_source(
            db,
            attempt,
            &r.freeze,
            &r.proof,
            (&r.parent, &r.commit, &r.tree),
            &r.hash,
        )?;
    }
    Ok(())
}
