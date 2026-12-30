use super::{
    Application, RestartAdmissionTicket, RestartReview, MAX_RESTART_BATCH,
    MAX_RESTART_REPLACEMENT_FAILURES, MAX_RESTART_SELECTION,
};
use crate::domain::RestartCandidateResult;
use crate::store::{json_hash, Store};
use anyhow::{bail, Context, Result};
use rusqlite::Transaction;
use std::collections::HashSet;

impl Application {
    pub(super) fn restart_request(
        operation_id: &str,
        selected: Option<&[String]>,
        reviews: Option<&[RestartReview]>,
    ) -> Result<(Vec<String>, String)> {
        if selected.is_some_and(|sessions| sessions.is_empty()) {
            bail!("Resume selected requires at least one session")
        }
        if operation_id.trim().is_empty() || operation_id.len() > 512 {
            bail!("operation_id is required and must be at most 512 bytes")
        }
        let mut ids = Vec::new();
        let mut seen = HashSet::new();
        if let Some(selected) = selected {
            for session in selected {
                if session.trim().is_empty() || session.len() > 512 {
                    bail!("Resume selected contains a blank or oversized session ID")
                }
                if seen.insert(session.clone()) {
                    ids.push(session.clone());
                    if ids.len() > MAX_RESTART_SELECTION {
                        bail!("Resume selected accepts at most {MAX_RESTART_SELECTION} distinct session IDs")
                    }
                }
            }
        }
        let request = if let Some(reviews) = reviews {
            if ids.is_empty()
                || selected.is_none_or(|selection| selection.len() != ids.len())
                || operation_id.contains('\0')
                || reviews.len() != ids.len()
                || reviews.iter().zip(&ids).any(|(review, id)| {
                    review.session_id != *id
                        || id.contains('\0')
                        || review.review_digest.len() != 64
                        || !review
                            .review_digest
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
            {
                bail!("Refresh the restart list and review each selected session again.")
            }
            serde_json::json!({"version":1,"mode":"selected","selected":ids,"reviews":reviews})
        } else if selected.is_some() {
            serde_json::json!({"mode":"selected","selected":ids})
        } else {
            serde_json::json!({"mode":"eligible"})
        };
        Ok((ids, json_hash(&request)?))
    }
}

fn valid_restart_id(value: &serde_json::Value) -> bool {
    value
        .as_str()
        .is_some_and(|id| !id.trim().is_empty() && id.len() <= 512 && !id.contains('\0'))
}

pub(super) fn restart_access_gate(
    db: &rusqlite::Connection,
    facts: &crate::recovery::RestartSessionFacts,
    background: bool,
) -> Result<Option<crate::recovery::RestartGate>> {
    if !crate::store::session_workspace_supported(db, &facts.session_id)? {
        return Ok(Some(crate::recovery::RestartGate::OriginalFolderRetired));
    }
    Ok(facts.task_access_gate(background))
}

// The same refusal blocks direct admission but omits a member of an existing queue.
fn restart_admission_refusal(code: &str) -> bool {
    use crate::recovery::RestartGate;

    let gates = [
        RestartGate::FreshOnlyRole,
        RestartGate::OriginalFolderRetired,
        RestartGate::ReplacementLimitReached,
        RestartGate::NativeBindingUnavailable,
        RestartGate::NativeHistoryMissing,
        RestartGate::CurrentCapabilityMissing,
        RestartGate::IsolatedValidation,
        RestartGate::CurrentAttemptMissing,
        RestartGate::CurrentGenerationMissing,
        RestartGate::CurrentConfigurationMissing,
        RestartGate::QueueHeld,
        RestartGate::ReviewDeliveryMissing,
        RestartGate::ControlHeld,
        RestartGate::AttentionHeld,
    ];
    matches!(code, "restart.explorer_inactive" | "restart.trip_not_ready")
        || gates.iter().any(|gate| gate.reason_code() == code)
}

pub(super) fn validate_restart_receipt(
    operation_id: &str,
    reviews: &[RestartReview],
    result: &serde_json::Value,
) -> Result<()> {
    const INVALID: &str = "The restart receipt is inconsistent. Check the request again.";
    let ids = reviews.iter().map(|r| &r.session_id).collect::<Vec<_>>();
    let outcomes = result["outcomes"].as_array().context(INVALID)?;
    let queued = result["queued_ids"].as_array().context(INVALID)?;
    let omitted = result["omitted_ids"].as_array().context(INVALID)?;
    if result.as_object().context(INVALID)?.len() != 8
        || result["operation_id"] != operation_id
        || result["mode"] != "selected"
        || result["selected_ids"] != serde_json::json!(ids)
        || outcomes.len() != ids.len()
        || queued.len() > MAX_RESTART_BATCH
        || result["omitted_count"] != omitted.len()
    {
        bail!(INVALID)
    }
    let single = ids.len() == 1;
    // Invalid accounting refuses the entire batch, identifying the same selected member on every row.
    let invalid_member = outcomes
        .first()
        .and_then(|row| row.get("invalid_session_id"));
    if let Some(member) = invalid_member {
        if single || !queued.is_empty() || !ids.iter().any(|id| member == id.as_str()) {
            bail!(INVALID)
        }
    }
    let mut state = "completed";
    let mut accepted = 0_usize;
    let mut rejected = 0_usize;
    for (row, id) in outcomes.iter().zip(ids) {
        let fields = row.as_object().context(INVALID)?.len();
        if row["session_id"] != id.as_str()
            || row.get("invalid_session_id") != invalid_member
            || (row["state"] != "admitting"
                && row["reason"].as_str().context(INVALID)?.trim().is_empty())
        {
            bail!(INVALID)
        }
        let valid_admission = valid_restart_id(&row["admission_id"]);
        match row["state"].as_str() {
            Some("admitting")
                if single
                    && valid_admission
                    && fields == 4
                    && row["review_digest"] == reviews[0].review_digest =>
            {
                state = "admitting"
            }
            Some(outcome @ ("resumed" | "queued_capacity")) if single => {
                if fields != 5
                    || row["replacement_failures"].as_u64().context(INVALID)?
                        >= u64::from(MAX_RESTART_REPLACEMENT_FAILURES)
                {
                    bail!(INVALID)
                }
                match (outcome, row["delivery"].as_str()) {
                    ("resumed", Some("running")) => state = "resumed",
                    ("queued_capacity", Some("not_attempted_capacity"))
                        if queued.first().is_some_and(|value| value == id.as_str()) =>
                    {
                        accepted += 1;
                        state = "queued";
                    }
                    _ => bail!(INVALID),
                }
            }
            Some("queued")
                if !single && fields == 5 && row["batch_operation_id"] == operation_id =>
            {
                let index = queued
                    .iter()
                    .position(|value| value == id.as_str())
                    .context(INVALID)?;
                if row["ordinal"] != index + 1 {
                    bail!(INVALID)
                }
                accepted += 1;
                state = "queued";
            }
            Some("held") => {
                match row["reason_code"].as_str() {
                    Some("restart.provider_failure_hold")
                        if fields == 5 && valid_restart_id(&row["hold_id"]) => {}
                    Some("restart.stop_pending") if fields == 4 => {}
                    Some("restart.workspace_held") if single && fields == 4 => {}
                    _ => bail!(INVALID),
                }
                rejected += 1
            }
            Some("omitted") => {
                use crate::recovery::RestartGate;

                let valid = match fields {
                    3 => true,
                    4 if row.get("candidate_state").is_some() => {
                        match row["candidate_state"].as_str() {
                            Some(
                                "pending_reconciliation"
                                | "blocked"
                                | "skipped"
                                | "resumed"
                                | "released_fresh_dispatch"
                                | "cancelled",
                            ) => true,
                            Some("admitting") => !single,
                            _ => false,
                        }
                    }
                    4 if row.get("batch_operation_id").is_some() => {
                        !single
                            && valid_restart_id(&row["batch_operation_id"])
                            && row["batch_operation_id"] != operation_id
                    }
                    4 => {
                        let code = row["reason_code"].as_str().context(INVALID)?;
                        code == "restart.review_changed"
                            || (single && code == "restart.invalid_accounting")
                            || code == RestartGate::TaskAccessChanged.reason_code()
                            || (!single
                                && code == RestartGate::ExplicitResumeRequired.reason_code())
                            || restart_admission_refusal(code)
                    }
                    5 => {
                        invalid_member.is_some()
                            && row["reason_code"] == "restart.invalid_accounting"
                    }
                    _ => false,
                };
                if !valid {
                    bail!(INVALID)
                }
                rejected += 1
            }
            Some("stale_outcome_ignored") if single && valid_admission && fields == 4 => {
                rejected += 1
            }
            Some("blocked") if single && row.get("delivery").is_none() => {
                let code = row["reason_code"].as_str().context(INVALID)?;
                if !restart_admission_refusal(code)
                    || fields != 5
                    || row["prior_reason"]
                        .as_str()
                        .context(INVALID)?
                        .trim()
                        .is_empty()
                {
                    bail!(INVALID)
                }
                rejected += 1
            }
            Some(outcome @ ("blocked" | "failed")) if single => {
                let admission = row.get("admission_id");
                if admission.is_some() && !valid_admission {
                    bail!(INVALID)
                }
                let delivery = row["delivery"].as_str().context(INVALID)?;
                let failures = row["replacement_failures"].as_u64().context(INVALID)?;
                let cap = u64::from(MAX_RESTART_REPLACEMENT_FAILURES);
                // A stale unreserved admission keeps its count. Reconciliation counts
                // proved failures but can block below the cap when authority changed.
                // A conflicting reservation is held without adding a failure.
                let valid = match (outcome, delivery, admission.is_some()) {
                    ("blocked", "uncertain_or_delivered", _)
                    | ("blocked", "proven_nondelivery", true) => failures < cap,
                    ("blocked", "preflight_failure" | "proven_nondelivery", false) => {
                        failures == cap
                    }
                    ("blocked", "proven_nondelivery_or_preflight", true) => failures <= cap,
                    ("failed", "preflight_failure" | "proven_nondelivery", false)
                    | ("failed", "proven_nondelivery_or_preflight", true) => {
                        (1..cap).contains(&failures)
                    }
                    _ => false,
                };
                if !valid || fields != 5 + usize::from(admission.is_some()) {
                    bail!(INVALID)
                }
                rejected += 1
            }
            _ => bail!(INVALID),
        }
        if !matches!(
            row["state"].as_str(),
            Some("queued" | "queued_capacity" | "resumed" | "admitting")
        ) && !omitted.iter().any(|value| value == id.as_str())
        {
            bail!(INVALID)
        }
    }
    if result["state"] != state || accepted != queued.len() || rejected != omitted.len() {
        bail!(INVALID)
    }
    Ok(())
}

pub(super) fn changed_restart_reviews<'a>(
    tx: &Transaction<'_>,
    reviews: &'a [RestartReview],
) -> Result<HashSet<&'a str>> {
    let ids = reviews
        .iter()
        .map(|r| r.session_id.as_str())
        .collect::<Vec<_>>();
    let current = crate::recovery::restart_review_digests(tx, &ids)?;
    Ok(reviews
        .iter()
        .filter(|r| current.get(&r.session_id) != Some(&r.review_digest))
        .map(|r| r.session_id.as_str())
        .collect())
}

pub(super) fn checked_restart_result(
    raw: &str,
    state: &str,
    session: &str,
) -> Result<RestartCandidateResult> {
    let result = RestartCandidateResult::parse(raw)?;
    result.validate_candidate_state(state, session)?;
    Ok(result)
}

pub(super) fn restart_operation_result(
    operation_id: Option<&str>,
    mode: &str,
    selected: &[String],
    queued: &[String],
    omitted: &[String],
    outcomes: Vec<serde_json::Value>,
) -> serde_json::Value {
    let state = if outcomes.iter().any(|outcome| {
        outcome.get("state").and_then(serde_json::Value::as_str) == Some("admitting")
    }) {
        "admitting"
    } else if outcomes
        .iter()
        .any(|outcome| outcome.get("state").and_then(serde_json::Value::as_str) == Some("resumed"))
    {
        "resumed"
    } else if !queued.is_empty() {
        "queued"
    } else {
        "completed"
    };
    serde_json::json!({
        "operation_id":operation_id,
        "mode":mode,
        "state":state,
        "selected_ids":selected,
        "queued_ids":queued,
        "omitted_ids":omitted,
        "omitted_count":omitted.len(),
        "outcomes":outcomes,
    })
}

/// The candidate stays as it was; the restart waits for its hold to end.
pub(super) fn held_restart_outcome(
    session: &str,
    held: &crate::store::ProviderFailureHeld,
) -> serde_json::Value {
    serde_json::json!({
        "session_id":session,"state":"held","reason":held.to_string(),
        "reason_code":"restart.provider_failure_hold","hold_id":held.hold_id,
    })
}

pub(super) fn restart_receipt_in(
    tx: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    reviews: Option<&[RestartReview]>,
) -> Result<Option<serde_json::Value>> {
    let receipt = Store::operation_receipt_in(
        tx,
        operation_id,
        "human_control",
        "restart_resume",
        request_hash,
    )?;
    if let (Some(reviews), Some(result)) = (reviews, &receipt) {
        validate_restart_receipt(operation_id, reviews, result)?;
    }
    Ok(receipt)
}

pub(super) fn insert_restart_receipt_in(
    tx: &Transaction<'_>,
    operation_id: &str,
    request_hash: &str,
    result: &serde_json::Value,
    now: &str,
) -> Result<()> {
    tx.execute(
        "INSERT INTO operation_receipts(operation_id,actor_key,operation_kind,request_hash,result_json,created_at)
         VALUES(?1,'human_control','restart_resume',?2,?3,?4)",
        rusqlite::params![operation_id, request_hash, result.to_string(), now],
    )?;
    Ok(())
}

pub(super) fn pending_restart_result(
    operation_id: &str,
    session: &str,
    admission_id: &str,
) -> serde_json::Value {
    restart_operation_result(
        Some(operation_id),
        "selected",
        &[session.to_owned()],
        &[],
        &[],
        vec![serde_json::json!({
            "session_id":session,"state":"admitting","admission_id":admission_id
        })],
    )
}

fn validate_pending_restart_receipt(
    operation_id: &str,
    stored_hash: &str,
    session: &str,
    admission: &str,
    raw: &str,
) -> Result<()> {
    let result: serde_json::Value = serde_json::from_str(raw)?;
    let row = &result["outcomes"][0];
    if result["state"] != "admitting" || row["admission_id"] != admission {
        bail!("Invalid pending restart receipt")
    }
    let review = match row.get("review_digest") {
        Some(value) => Some(RestartReview {
            session_id: session.into(),
            review_digest: value
                .as_str()
                .context("Invalid restart review digest")?
                .into(),
        }),
        None => None,
    };
    // A missing digest is legacy only if the original hash proves the legacy request.
    let reviews = review.as_ref().map(std::slice::from_ref);
    let (_, hash) =
        Application::restart_request(operation_id, Some(&[session.to_owned()]), reviews)?;
    if hash != stored_hash {
        bail!("Pending restart receipt does not match its original request")
    }
    if let Some(reviews) = reviews {
        validate_restart_receipt(operation_id, reviews, &result)?;
    } else if result != pending_restart_result(operation_id, session, admission) {
        bail!("Invalid pending restart receipt")
    }
    Ok(())
}

pub(crate) fn settle_interrupted_restart_receipt(
    tx: &Transaction<'_>,
    session: &str,
    admission: &str,
    outcome: serde_json::Value,
) -> Result<()> {
    // A direct retry can belong to an older batch. Only its own pending
    // receipt carries the admission ID. Queued batch receipts stay unchanged.
    let pending = {
        let mut query = tx.prepare(
            "SELECT operation_id,request_hash,result_json FROM operation_receipts
             WHERE actor_key='human_control' AND operation_kind='restart_resume'
               AND CASE WHEN json_valid(result_json) THEN
                 json_extract(result_json,'$.operation_id')=operation_id
                 AND json_extract(result_json,'$.state')='admitting'
                 AND json_extract(result_json,'$.outcomes[0].session_id')=?1
                 AND json_extract(result_json,'$.outcomes[0].admission_id')=?2
               ELSE 0 END LIMIT 2",
        )?;
        let rows = query
            .query_map([session, admission], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    let (operation_id, stored_hash, raw) = match pending.as_slice() {
        [] => return Ok(()),
        [row] => row,
        _ => bail!("multiple restart receipts claim the same admission"),
    };
    if outcome["session_id"] != session || outcome["admission_id"] != admission {
        bail!("Invalid pending restart receipt")
    }
    validate_pending_restart_receipt(operation_id, stored_hash, session, admission, raw)?;
    let changed = tx.execute(
        "UPDATE operation_receipts SET result_json=json_set(result_json,
            '$.state','completed','$.omitted_ids',json_array(?1),'$.omitted_count',1,
            '$.outcomes',json_array(json(?2)))
         WHERE actor_key='human_control' AND operation_kind='restart_resume' AND request_hash=?3
           AND operation_id=?5 AND CASE WHEN result_json=?6 THEN
             json_extract(result_json,'$.operation_id')=operation_id
             AND json_extract(result_json,'$.state')='admitting'
             AND json_extract(result_json,'$.outcomes[0].session_id')=?1
             AND json_extract(result_json,'$.outcomes[0].admission_id')=?4
           ELSE 0 END",
        rusqlite::params![
            session,
            outcome.to_string(),
            stored_hash,
            admission,
            operation_id,
            raw
        ],
    )?;
    if changed != 1 {
        bail!("Interrupted restart receipt changed before settlement")
    }
    Ok(())
}

pub(super) fn update_restart_receipt_in(
    tx: &Transaction<'_>,
    ticket: &RestartAdmissionTicket,
    result: &serde_json::Value,
) -> Result<()> {
    let Some((operation_id, request_hash)) = ticket.receipt.as_ref() else {
        return Ok(());
    };
    let raw: String = tx.query_row(
        "SELECT result_json FROM operation_receipts
         WHERE operation_id=?1 AND actor_key='human_control' AND operation_kind='restart_resume'
           AND request_hash=?2",
        rusqlite::params![operation_id, request_hash],
        |row| row.get(0),
    )?;
    validate_pending_restart_receipt(
        operation_id,
        request_hash,
        &ticket.session_id,
        &ticket.admission_id,
        &raw,
    )?;
    let changed = tx.execute(
        "UPDATE operation_receipts SET result_json=?1
         WHERE operation_id=?2 AND actor_key='human_control' AND operation_kind='restart_resume'
           AND request_hash=?3 AND json_extract(result_json,'$.operation_id')=operation_id
           AND json_extract(result_json,'$.state')='admitting'
           AND json_extract(result_json,'$.outcomes[0].session_id')=?4
           AND json_extract(result_json,'$.outcomes[0].admission_id')=?5 AND result_json=?6",
        rusqlite::params![
            result.to_string(),
            operation_id,
            request_hash,
            ticket.session_id,
            ticket.admission_id,
            raw
        ],
    )?;
    if changed != 1 {
        bail!("durable restart operation receipt changed before outcome publication")
    }
    Ok(())
}
