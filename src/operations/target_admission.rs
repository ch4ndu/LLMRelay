// A request may be dispatched by a later tick, and the session owner may
// spawn after another writer commits. Persist only the exact handoff digest.
use crate::delivery::target::gate::{self, Held, Permit, Step};
use crate::domain::RoleKind;
use crate::provider_compatibility::BundleSet;
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

fn record(db: &Connection, kind: &str, id: &str, key: &str, pin: &str) -> Result<()> {
    db.execute(
        "INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
         VALUES(?1,?2,'service','target.admission',?3,?4,json_object('binding',?5),?6)",
        params![uuid::Uuid::new_v4().to_string(), key, kind, id, pin, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

fn matches(db: &Connection, kind: &str, id: &str, key: &str, pin: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE entity_kind=?1 AND entity_id=?2
          AND operation_id=?3 AND actor_kind='service' AND event_code='target.admission'
          AND json_extract(detail_json,'$.binding')=?4)",
        params![kind, id, key, pin],
        |r| r.get(0),
    )?)
}

pub(crate) fn single(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    step: Step,
    permit: Option<&Permit>,
) -> Result<()> {
    if let Some(permit) = permit {
        permit.recheck(db, attempt, step).context(Held)?;
    } else {
        ensure!(
            gate::pin(db, bundles, attempt).context(Held)?.is_none(),
            Held
        );
    }
    Ok(())
}

pub(crate) fn bind_review(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    request: &str,
    permit: Option<Permit>,
) -> Result<()> {
    if let Some(permit) = permit {
        let reservation = permit.bind(db, request).context(Held)?;
        let pin = gate::review_pin(db, bundles, attempt, request)
            .context(Held)?
            .context(Held)?;
        reservation.recheck(db, attempt, request).context(Held)?;
        record(db, "review_request", request, request, &pin)?;
    } else {
        ensure!(gate::pin(db, bundles, attempt)?.is_none(), Held);
    }
    Ok(())
}

pub(crate) fn review(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    request: &str,
) -> Result<()> {
    let Some(pin) = gate::review_pin(db, bundles, attempt, request).context(Held)? else {
        return Ok(());
    };
    if matches(db, "review_request", request, request, &pin)? {
        return Ok(());
    }
    let pin = gate::replacement_pin(db, attempt, request)
        .context(Held)?
        .context(Held)?;
    ensure!(
        matches(db, "review_replacement", request, request, &pin)?,
        Held
    );
    Ok(())
}

pub(crate) fn bind_replacement(db: &Connection, attempt: &str, request: &str) -> Result<()> {
    if let Some(pin) = gate::replacement_pin(db, attempt, request).context(Held)? {
        record(db, "review_replacement", request, request, &pin)?;
    }
    Ok(())
}

pub(crate) fn launch(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    role: RoleKind,
    permit: Option<&Permit>,
) -> Result<Option<String>> {
    let Some(pin) = gate::pin(db, bundles, attempt).context(Held)? else {
        ensure!(permit.is_none(), Held);
        return Ok(None);
    };
    if role.is_reviewer() {
        let request: String = db
            .query_row(
                "SELECT id FROM review_requests WHERE attempt_id=?1 AND review_kind=CASE ?2
               WHEN 'plan_reviewer' THEN 'plan' WHEN 'code_reviewer' THEN 'code'
               WHEN 'final_verifier' THEN 'final' END
             AND delivery_state IN ('reserved','nondelivered') ORDER BY rowid DESC LIMIT 1",
                params![attempt, role.to_string()],
                |r| r.get(0),
            )
            .optional()?
            .context(Held)?;
        review(db, bundles, attempt, &request)?;
    } else if let Some(permit) = permit {
        permit
            .recheck(db, attempt, Step::InitialWork)
            .context(Held)?;
    } else {
        gate::ordinary(db, attempt, Step::FreshWork)?;
    }
    ensure!(
        gate::pin(db, bundles, attempt).context(Held)?.as_ref() == Some(&pin),
        Held
    );
    Ok(Some(pin))
}

fn session_pin(
    db: &Connection,
    bundles: &BundleSet,
    session: &str,
    epoch: &str,
) -> Result<Option<String>> {
    let Some((attempt, generation, current)) = db
        .query_row(
            "SELECT g.attempt_id,g.id,s.transcript_epoch FROM sessions s
         JOIN role_generations g ON g.id=s.role_generation_id WHERE s.id=?1",
            [session],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    let Some(pin) = gate::pin(db, bundles, &attempt)? else {
        return Ok(None);
    };
    ensure!(current == epoch, Held);
    let command: String = db.query_row(
        "SELECT json_array(s.launch_config_json,s.capability_key,s.capability_identity_json,
           g.role,g.config_revision,g.authority_generation)
         FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id WHERE s.id=?1",
        [session],
        |r| r.get(0),
    )?;
    Ok(Some(crate::store::json_hash(&(
        pin, generation, epoch, command,
    ))?))
}

pub(crate) fn bind_session(
    db: &Connection,
    bundles: &BundleSet,
    session: &str,
    epoch: &str,
) -> Result<()> {
    if let Some(pin) = session_pin(db, bundles, session, epoch).context(Held)? {
        record(db, "session", session, epoch, &pin)?;
    }
    Ok(())
}

pub(crate) fn spawn(
    db: &Connection,
    bundles: &BundleSet,
    session: &str,
    epoch: &str,
) -> Result<()> {
    if let Some(pin) = session_pin(db, bundles, session, epoch).context(Held)? {
        ensure!(matches(db, "session", session, epoch, &pin)?, Held);
        let (reviewer, generation, revision, request): (bool, String, i64, Option<String>) = db.query_row(
            "SELECT g.role IN ('plan_reviewer','code_reviewer','final_verifier'),g.id,g.config_revision,r.id
             FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN attempts a ON a.id=g.attempt_id
             LEFT JOIN review_requests r ON r.attempt_id=a.id AND r.session_id=s.id
               AND r.role_generation_id=g.id AND r.settings_revision=g.config_revision
               AND r.verdict IS NULL AND r.ambiguity_state='none'
               AND r.delivery_state IN ('launching','delivered')
               AND r.candidate_hash=CASE r.review_kind WHEN 'plan' THEN a.plan_hash ELSE a.candidate_hash END
               AND r.rowid=(SELECT max(rowid) FROM review_requests WHERE attempt_id=a.id)
             WHERE s.id=?1 AND s.transcript_epoch=?2 AND s.status IN ('launch_reserved','running')",
            params![session, epoch], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).optional()?.context(Held)?;
        if reviewer {
            crate::review::require_review_input(
                db,
                &request.context(Held)?,
                session,
                &generation,
                revision,
            )?;
        }
    }
    Ok(())
}
