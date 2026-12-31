use super::{
    history::Retirement,
    model::{Checkpoint, HoldReason, Observation, Source, Verdict},
    wire::{self, Command, Decision, Reason, Scope},
};
use crate::{
    delivery, operations, review,
    store::json_hash,
    workflow::{self, progression, task_access},
    workspace::{overlay::Input, reservation},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};

#[cfg(test)]
pub(in crate::delivery) mod tests;

pub(super) enum Eligibility {
    Blocked(Reason),
    Ready(Box<Ready>),
}

#[derive(PartialEq)]
pub(super) struct Ready {
    pub source: Source,
    pub retirement: Option<Retirement>,
    pub project: String,
    pub branch: String,
    pub selected: Option<Input>,
    pub trip: bool,
    pub accepted: bool,
    pub published: bool,
    pub paused: bool,
    pub active_access: bool,
    pub remote_available: bool,
    binding: String,
}

struct State {
    attention: String,
    status: String,
    lifecycle: String,
    branch: String,
    trip: bool,
    remote_available: bool,
    facts: String,
}

fn state(db: &Connection, scope: &Scope, held: bool) -> Result<Option<State>> {
    let task_access::AcceptedResult { accepted, identity } = task_access::accepted_result(db)?;
    Ok(db.query_row(
        &format!(
            "SELECT t.attention,a.status,t.lifecycle,q.branch,coalesce(b.family,'trip')='trip',
            d.repository IS NOT NULL,
            json_array(t.title,t.description,t.acceptance_criteria_json,
              a.phase,a.plan_hash,a.scope_hash,a.configuration_hash,a.selected_checks_revision,
              a.manager_conformance_revision,{identity},b.definition_hash,b.selection_hash,
              d.version,d.registration,d.repository,c.id,c.parked_generation,
              (SELECT json_group_array(json_array(operation_id,request_hash,json_extract(result_json,'$.state'))
                ORDER BY rowid) FROM operation_receipts WHERE actor_key=t.id AND operation_kind='pull_request_v5'),
              (SELECT json_group_array(json_array(check_id,revision,required,rowid,selected_by_generation_id) ORDER BY rowid)
               FROM trip_selected_checks WHERE attempt_id=a.id AND revision=a.selected_checks_revision),
              (SELECT json_group_array(json_array(check_id,revision,rowid,selected_by) ORDER BY rowid)
               FROM workflow_check_selections WHERE attempt_id=a.id),
              (SELECT json_group_array(json_array(id,state,selected_check_revision,profile_binding_hash)
                ORDER BY rowid) FROM workflow_result_bindings WHERE attempt_id=a.id),
              (SELECT json_group_array(json_array(v.id,v.check_key,v.acceptance_rows_json) ORDER BY v.id)
               FROM trip_project_state ps JOIN trip_verification_checks v
                 ON v.config_revision_id=ps.active_config_revision_id AND v.enabled=1
               WHERE ps.project_id=p.id AND coalesce(b.family,'trip')='trip'),
              (SELECT json_group_array(json_array(id,check_key,acceptance_rows_json,command_kind,
                executable,arguments_json,shell_command,cwd,timeout_seconds,relevant_inputs_json,
                invalidation_json) ORDER BY id) FROM execution_verification_checks
               WHERE execution_config_revision_id=b.execution_config_revision_id))
         FROM tasks t JOIN attempts a ON a.task_id=t.id
         JOIN projects p ON p.id=t.project_id AND p.internal_purpose IS NULL
         JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
         JOIN workspaces w ON w.attempt_id=a.id AND w.repository_identity=p.repository_identity
           AND w.path!=p.repository_path AND w.state='ready'
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
           AND c.repository_identity=w.repository_identity
           AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
         LEFT JOIN workflow_run_bindings b ON b.attempt_id=a.id
         LEFT JOIN task_workflow_selections choice ON choice.task_id=t.id
         LEFT JOIN delivery_repositories d ON d.project_id=p.id
         WHERE t.id=?1 AND a.id=?2 AND t.version=?3 AND p.id=?4 AND t.archived_at IS NULL
           AND a.setup_operation_id IS NULL
           AND coalesce(choice.family,'trip')=coalesce(b.family,'trip')
           AND (b.attempt_id IS NULL OR (b.definition_state='available' AND b.family IN ('trip','single_agent')))
           AND a.rowid=(SELECT max(rowid) FROM attempts WHERE task_id=t.id)
           AND ((t.lifecycle='in_progress' AND a.status IN ('running','held','needs_input')
                 AND a.human_acceptance_at IS NULL AND (c.parked_generation IS NULL OR ?5))
             OR (t.lifecycle='awaiting_review' AND a.status IN ('running','held')
                 AND a.human_acceptance_at IS NULL)
             OR (t.lifecycle='done' AND a.status='done' AND {accepted}
                 AND a.accepted_snapshot_id IS NOT NULL))
           AND (c.parked_generation IS NULL OR EXISTS(SELECT 1 FROM parked_claims WHERE id=c.id))
           AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
           AND NOT EXISTS(SELECT 1 FROM task_access_grants g WHERE g.task_id=t.id
             AND g.state IN ('queued','active') AND g.attempt_id IS NOT a.id)
           AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND intent IS NOT NULL)
           AND NOT EXISTS(SELECT 1 FROM chat_project_leases WHERE project_id=p.id)"
        ),
        params![scope.task_id, scope.attempt_id, scope.task_version, scope.project_id, held],
        |r| Ok(State {
            attention: r.get(0)?,
            status: r.get(1)?,
            lifecycle: r.get(2)?,
            branch: r.get(3)?,
            trip: r.get(4)?,
            remote_available: r.get(5)?,
            facts: r.get(6)?,
        }),
    ).optional()?)
}

pub(super) fn pending(db: &Connection, scope: &Scope, own: Option<&Command>) -> Result<bool> {
    let mut stmt = db.prepare(
        "SELECT operation_id,request_hash,state,json_extract(result_json,'$.request'),
                action,proposal_id,attempt_id,task_version
         FROM target_operations WHERE task_id=?1 AND state IN ('pending','uncertain')",
    )?;
    let mut rows = stmt.query([&scope.task_id])?;
    let Some(row) = rows.next()? else {
        return Ok(own.is_none());
    };
    let Some(command) = own else {
        return Ok(false);
    };
    let Some(raw) = row.get::<_, Option<String>>(3)? else {
        return Ok(false);
    };
    let original = wire::command(wire::COMMAND, &serde_json::from_str(&raw)?)?;
    // A refresh can name the proposal displayed in the report. Its operation
    // creates a new proposal, so the database never points it at the old one.
    let proposal = match command.decision {
        Decision::Compare { .. } => None,
        _ => command.proposal_id.as_ref(),
    };
    let valid = command.target == *scope
        && row.get::<_, String>(0)? == command.operation_id
        && row.get::<_, String>(1)? == command.request_hash()?
        && row.get::<_, String>(2)? == "pending"
        && original == *command
        && serde_json::to_value(command.decision.action())? == row.get::<_, String>(4)?
        && row.get::<_, Option<String>>(5)?.as_ref() == proposal
        && row.get::<_, Option<String>>(6)? == scope.attempt_id
        && row.get::<_, i64>(7)? == scope.task_version;
    Ok(valid && rows.next()?.is_none())
}

// Called while the retained link cursor pins the same database snapshot.
pub(super) fn retained_read(
    db: &Connection,
    grant: Option<&Command>,
    proposal: &str,
    project: &str,
    source: &Source,
    lifecycle: &str,
) -> Result<bool> {
    let seal = seal(db, source)?;
    if seal.is_none() && source.accepted_snapshot_id.is_some() {
        return Ok(false);
    }
    if source.review.is_none()
        && super::settlement::parking_evidence(db, &source.task_id, false).is_err()
    {
        return Ok(false);
    }
    if seal == Some(Seal::AwaitingReview) {
        let scope = Scope {
            project_id: project.into(),
            task_id: source.task_id.clone(),
            attempt_id: Some(source.attempt_id.clone()),
            task_version: source.task_version,
        };
        let Some((latest, saved)) = super::history::latest_comparison(db, &scope)? else {
            return Ok(false);
        };
        if latest != proposal
            || &saved.point().source != source
            || !retained_review(db, project, proposal, saved.point())?
        {
            return Ok(false);
        }
    }
    let Some(command) = grant else {
        return Ok(db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM target_operations WHERE task_id=?1
               AND state IN ('pending','uncertain'))",
            [&source.task_id],
            |row| row.get(0),
        )?);
    };
    let scope = &command.target;
    let (Decision::Grant { quote_version, .. } | Decision::SetLimit { quote_version, .. }) =
        &command.decision
    else {
        return Ok(false);
    };
    Ok(lifecycle == "backlog"
        && scope.project_id == project
        && scope.task_id == source.task_id
        && scope.attempt_id.as_ref() == Some(&source.attempt_id)
        && command.proposal_id.as_deref() == Some(proposal)
        && scope.task_version == *quote_version
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND version=?2)",
            params![scope.task_id, quote_version],
            |row| row.get::<_, bool>(0),
        )?
        && pending(db, scope, Some(command))?
        && super::history::matching(db, command)?
            .is_some_and(|entry| entry.progress == Some(super::history::Progress::Reserved)))
}

#[derive(PartialEq)]
pub(super) enum Seal {
    AwaitingReview,
    Accepted,
}

// The final freeze precedes the human decision. Both states must remain
// independently parkable when an unused link is retired.
pub(super) fn seal(db: &Connection, s: &Source) -> Result<Option<Seal>> {
    let Some(id) = &s.accepted_snapshot_id else {
        return Ok(None);
    };
    let decided = task_access::accepted_result(db)?.accepted;
    let accepted = db.query_row(
        &format!(
            "SELECT t.lifecycle='done' FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN snapshots v ON v.id=a.accepted_snapshot_id AND v.attempt_id=a.id
           AND v.workspace_id=?3 AND v.complete=1 AND v.manifest_hash=?4 AND v.candidate_head=?6
         WHERE a.id=?1 AND t.id=?2 AND v.id=?8 AND a.candidate_hash=?4
           AND a.setup_operation_id IS NULL AND t.archived_at IS NULL
           AND ((t.lifecycle='done' AND a.status='done' AND {decided})
             OR (t.lifecycle='awaiting_review' AND a.status='running' AND a.human_acceptance_at IS NULL
               AND ((t.attention='none' AND ?11 IS NULL)
                 OR (t.attention='needs_human_review' AND ?11='needs_human_review'))
               AND a.phase IN ('awaiting_human','awaiting_human_review') AND v.kind='accepted'
               AND v.workspace_hash=?4 AND v.original_base=?5 AND v.snapshot_base=?6
               AND EXISTS(SELECT 1 FROM snapshots candidate WHERE candidate.id=?7
                 AND candidate.attempt_id=a.id AND candidate.manifest_json=v.manifest_json)
               AND EXISTS(SELECT 1 FROM target_latest_requests r WHERE r.id=?9 AND r.attempt_id=a.id
                 AND r.review_kind='final' AND r.verdict='approved' AND r.candidate_hash=?4
                 AND r.delivery_state='finished')
               AND EXISTS(SELECT 1 FROM freeze_intents f JOIN freeze_intents c ON c.id=?10
                   AND c.attempt_id=a.id AND c.kind='candidate' AND c.state='complete'
                   AND c.result_snapshot_id=?7
                 WHERE f.attempt_id=a.id AND f.kind='accepted' AND f.state='complete'
                   AND f.result_snapshot_id=v.id AND f.rowid>c.rowid
                   AND NOT EXISTS(SELECT 1 FROM freeze_intents n WHERE n.attempt_id=a.id
                     AND n.kind='accepted' AND n.rowid>f.rowid))))"
        ),
        params![s.attempt_id, s.task_id, s.workspace_id, s.candidate_hash, s.base, s.head,
            s.snapshot_id, id, s.review.as_ref().map(|r| &r.request_id), s.round_id,
            serde_json::to_value(&s.prior_hold)?.as_str()],
        |row| row.get::<_, bool>(0),
    ).optional()?;
    Ok(match accepted {
        Some(true) => Some(Seal::Accepted),
        Some(false) if uuid::Uuid::parse_str(id).is_ok_and(|key| key.to_string() == *id) => {
            Some(Seal::AwaitingReview)
        }
        _ => None,
    })
}

pub(super) fn retained_review(
    db: &Connection,
    project: &str,
    proposal: &str,
    point: &Checkpoint,
) -> Result<bool> {
    let s = &point.source;
    let Ok(mode) = super::successor::kind(
        db,
        point,
        published(db, s, project, &point.target.branch)?,
        point.combined_tree.is_none(),
    ) else {
        return Ok(false);
    };
    Ok(review_proof(db, s)?.is_some()
        && access(db, &s.attempt_id, false).is_ok()
        && super::successor::replacement_setup(db, project, s)
        && crate::trip::require_attempt_ready_state(db, &s.attempt_id, None).is_ok()
        && reservation::input(db, &s.task_id)?
            .as_ref()
            .map(json_hash)
            .transpose()?
            == point.selected_input_hash
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links l
             JOIN target_operations o ON o.operation_id=l.link_id AND o.proposal_id=l.proposal_id
             JOIN target_evidence e ON e.operation_id=l.link_id AND e.proposal_id=l.proposal_id
             JOIN target_evidence c ON c.operation_id=l.proposal_id AND c.checkpoint_hash=e.checkpoint_hash
               AND c.restore_id IS e.restore_id
             WHERE l.proposal_id=?1 AND l.disposition!='retired' AND o.action='link' AND o.state='applied'
               AND json_extract(o.result_json,'$.request.decision.replay')=?2)",
            params![proposal, serde_json::to_value(mode)?.as_str()],
            |row| row.get::<_, bool>(0),
        )?)
}

pub(super) fn busy(db: &Connection, task: &str, attempt: &str) -> Result<Option<Reason>> {
    if db.query_row(review::ACTIVE_WRITER_SQL, [attempt], |r| r.get::<_, bool>(0))?
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1
                AND delivery_state IN ('launching','delivered','ambiguous'))
             OR EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=?1 AND required=1 AND state!='yielded')
             OR EXISTS(SELECT 1 FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
                WHERE g.attempt_id=?1 AND r.consumed_at IS NULL
                  AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=r.id))
             OR EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=?1 AND finished_at IS NULL)",
            [attempt], |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(Some(Reason::WaitForRound));
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=?1
            AND state IN ('opening','open','unknown'))",
        [task],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(Some(Reason::ClosePane));
    }
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            WHERE g.attempt_id=?1 AND s.status='running' AND g.role='manager'
              AND s.readiness_state='idle_candidate')",
        [attempt], |r| r.get::<_, bool>(0),
    )? {
        return Ok(Some(Reason::PauseNow));
    }
    for (_, sql) in operations::REWORK_PARENT_FENCES {
        if db.query_row(sql, [attempt], |r| r.get::<_, bool>(0))? {
            return Ok(Some(Reason::ResolveRequest));
        }
    }
    let blocked = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=?1 AND state='issued')
         OR EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=?1 AND delivery_state='reserved')
         OR EXISTS(SELECT 1 FROM role_generations g WHERE g.attempt_id=?1
            AND NOT EXISTS(SELECT 1 FROM sessions WHERE role_generation_id=g.id))
         OR EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            WHERE g.attempt_id=?1 AND (s.desired_running!=0 OR json_extract(s.exit_json,'$.capture_incomplete')=1
              OR json_extract(s.exit_json,'$.descendants_remained_after_kill')=1))
         OR EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=?1)
         OR EXISTS(SELECT 1 FROM checkout_mutations WHERE attempt_id=?1)
         OR EXISTS(SELECT 1 FROM rework_intents WHERE parent_attempt_id=?1 AND state!='cancelled')",
        [attempt], |r| r.get::<_, bool>(0),
    )?;
    let unresolved = blocked
        || !workflow::unsettled_effects(db, attempt)?.is_empty()
        || crate::store::provider_failure_hold_in_attempt(db, attempt)?.is_some();
    Ok(unresolved.then_some(Reason::ResolveRequest))
}

#[derive(Debug, PartialEq)]
struct ReviewProof {
    binding: String,
    retirement: Option<Retirement>,
}

pub(super) fn linked_turn(
    db: &Connection,
    saved: &super::history::Saved,
) -> Result<Option<super::settlement::Turn>> {
    let proof = review_proof(db, &saved.point().source)?.context("Check the parked review.")?;
    ensure!(
        proof.retirement.as_ref() == saved.settlement(),
        "Check the original review settlement."
    );
    Ok(proof.retirement.and_then(|r| r.turn))
}

fn review_proof(db: &Connection, s: &Source) -> Result<Option<ReviewProof>> {
    // Read-only opens can see an earlier target extension until the next writable open.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='target_latest_requests')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(None);
    }
    // A retired reservation with no delivery is not an interrupted independent review.
    let row: Option<(String, String, String, String)> = db.query_row(
        "SELECT json_array(r.id,r.session_id,r.role_generation_id,r.handoff_hash,r.delivery_state,
            r.updated_at,r.review_scope_hash,r.settings_revision),r.handoff_json,r.handoff_hash,r.id
         FROM target_latest_requests r JOIN freeze_intents f ON f.id=?2 AND f.attempt_id=r.attempt_id
         JOIN sessions x ON x.id=r.session_id AND x.role_generation_id=r.role_generation_id
         JOIN role_generations g ON g.id=x.role_generation_id AND g.attempt_id=r.attempt_id
         WHERE r.attempt_id=?1 AND r.candidate_hash=?3 AND r.budget_spent_at IS NOT NULL
           AND g.status='exited' AND g.config_revision=r.settings_revision
           AND x.status='exited' AND x.validation_cell IS NULL
           AND (r.ambiguity_state='none' OR (?6 IS NULL AND r.ambiguity_state='human_abandoned_after_verified_quiescence'))
           AND ((r.review_kind='code' AND g.role='code_reviewer')
             OR (r.review_kind='final' AND g.role='final_verifier'))
           AND julianday(r.created_at)>=julianday(f.updated_at)
           AND NOT EXISTS(SELECT 1 FROM sessions other JOIN role_generations prior
             ON prior.id=other.role_generation_id AND prior.attempt_id=g.attempt_id
             WHERE other.id!=x.id AND other.provider=x.provider AND length(trim(x.native_session_id))>0
               AND other.native_session_id=x.native_session_id AND prior.role!=g.role)
           AND json_extract(r.handoff_json,'$.task_id')=?4
           AND json_extract(r.handoff_json,'$.attempt_id')=?1
           AND json_extract(r.handoff_json,'$.candidate_hash')=?3
           AND (json_type(r.handoff_json,'$.snapshot_id') IS NULL OR json_extract(r.handoff_json,'$.snapshot_id')=?5)
           AND (json_type(r.handoff_json,'$.round_id') IS NULL OR json_extract(r.handoff_json,'$.round_id')=?2)
           AND ((r.id=?6 AND r.delivery_state='finished' AND
             (SELECT count(*) FROM role_results rr WHERE rr.role_generation_id=g.id AND rr.session_id=x.id
                AND rr.outcome=r.verdict AND rr.consumed_at IS NOT NULL
                AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
                AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
                AND json_extract(rr.metadata_json,'$.candidate_hash')=r.candidate_hash
                AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id))=1)
            OR (?6 IS NULL AND r.delivery_state='abandoned' AND r.verdict IS NULL
              AND NOT EXISTS(SELECT 1 FROM role_results WHERE session_id=x.id
                  AND json_extract(metadata_json,'$.review_request_id')=r.id)))",
        params![s.attempt_id, s.round_id, s.candidate_hash, s.task_id, s.snapshot_id,
            s.review.as_ref().map(|r| &r.request_id)],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    let Some((binding, handoff, hash, request)) = row else {
        return Ok(None);
    };
    let handoff: serde_json::Value = serde_json::from_str(&handoff)?;
    if json_hash(&handoff)? != hash {
        return Ok(None);
    }
    let retirement = if s.review.is_none() {
        let Some(retired) = Retirement::authenticate(db, s, request)? else {
            return Ok(None);
        };
        Some(retired)
    } else {
        None
    };
    Ok(Some(ReviewProof {
        binding,
        retirement,
    }))
}

fn prior_comparison(db: &Connection, attempt: &str) -> Result<Option<HoldReason>> {
    // Carry the reason from the same sealed review at the pre-pause version,
    // never the consent that preceded the pause.
    let mut stmt = db.prepare(
        "SELECT p.*,c.expected_version,t.project_id,o.result_json,o.request_hash
         FROM controls c JOIN target_bound_sources p ON p.attempt_id=c.attempt_id
         JOIN tasks t ON t.id=p.task_id
         JOIN target_operations o ON o.operation_id=p.proposal_id AND o.state='applied'
         WHERE c.attempt_id=?1 AND c.kind='pause_now' AND c.state='finished'
           AND o.sequence=(SELECT max(sequence) FROM target_operations
             WHERE task_id=t.id AND action='compare' AND task_version<=c.expected_version)
           AND c.rowid=(SELECT max(rowid) FROM controls WHERE attempt_id=?1
             AND kind='pause_now' AND state='finished')",
    )?;
    let mut rows = stmt.query([attempt])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let Some(code) = row.get::<_, Option<String>>("prior_hold")? else {
        return Ok(None);
    };
    let prior = serde_json::from_value(code.into())?;
    let s = super::source_row(db, row, Some(prior))?;
    let id: String = row.get("proposal_id")?;
    let project: String = row.get("project_id")?;
    comparison_receipt(row, &s, &id, &project)?;
    ensure!(
        super::grant_chain(db, &id, &project, &s, row.get("expected_version")?)?,
        "Review the decision made before the pause."
    );
    Ok(s.prior_hold)
}

fn comparison_receipt(
    row: &rusqlite::Row<'_>,
    s: &Source,
    id: &str,
    project: &str,
) -> Result<bool> {
    let receipt = wire::Receipt::read(&row.get::<_, String>("result_json")?)?;
    let request = receipt.request;
    let Decision::Compare { live } = request.decision else {
        anyhow::bail!("Check the original comparison request.");
    };
    ensure!(
        receipt.state == super::OperationState::Applied
            && request.operation_id == id
            && request.request_hash()? == row.get::<_, String>("request_hash")?
            && request.target.project_id == project
            && request.target.task_id == s.task_id
            && request.target.attempt_id.as_ref() == Some(&s.attempt_id)
            && request.target.task_version == s.task_version,
        "Check the original comparison request."
    );
    Ok(live)
}

fn hold(db: &Connection, attempt: &str, state: &State) -> Result<Option<HoldReason>> {
    let paused = state.attention == "paused";
    if paused {
        ensure!(state.status == "held" && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM controls c JOIN target_source_heads h ON h.attempt_id=c.attempt_id
             JOIN freeze_intents f ON f.id=h.round_id
             WHERE c.attempt_id=?1 AND c.kind='pause_now' AND c.state='finished'
               AND julianday(c.created_at)>=julianday(f.updated_at)
               AND NOT EXISTS(SELECT 1 FROM controls n WHERE n.attempt_id=c.attempt_id AND n.rowid>c.rowid
                   AND n.kind IN ('continue','run_next','pause_now','cancel') AND n.state='finished'))",
            [attempt], |r| r.get::<_, bool>(0),
        )?, "Wait for Pause now to finish.");
        if let Some(saved) = prior_comparison(db, attempt)? {
            return Ok(Some(saved));
        }
    }
    let (reason, cleared, repair_held): (Option<String>, bool, bool) = db.query_row(
        "SELECT CASE WHEN e.created_at>=f.updated_at AND (r.id IS NULL OR e.created_at>=r.updated_at)
            AND json_extract(e.detail_json,'$.attention')='needs_input'
            THEN json_extract(e.detail_json,'$.reason') END,h.cleared,
            EXISTS(SELECT 1 FROM audit_events v WHERE v.entity_kind='review_request'
              AND v.entity_id=r.id AND v.event_code='review.result.applied'
              AND json_extract(v.detail_json,'$.verdict')=r.verdict
              AND json_extract(v.detail_json,'$.repair_held')=1)
         FROM target_source_heads h JOIN freeze_intents f ON f.id=h.round_id
         LEFT JOIN review_requests r ON r.id=h.request_id
         LEFT JOIN audit_events e ON e.rowid=(SELECT max(rowid) FROM audit_events
           WHERE entity_kind='attempt' AND entity_id=?1 AND event_code='attempt.attention.changed')
         WHERE h.attempt_id=?1",
        [attempt], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(match state.attention.as_str() {
        "none" | "needs_review_budget"
            if state.trip && review::ordinary_code_review_cap_reached(db, attempt)? =>
        {
            Some(HoldReason::ReviewBudgetExhausted)
        }
        "needs_review_budget" => Some(HoldReason::NeedsReviewBudget),
        "needs_human_review" => Some(HoldReason::NeedsHumanReview),
        "needs_input" | "paused" => match reason.as_deref() {
            Some("review_needs_rework") => Some(HoldReason::ReviewNeedsRework),
            Some("workflow.review_budget_exhausted") => Some(HoldReason::ReviewBudgetExhausted),
            _ if !paused || repair_held => Some(HoldReason::NeedsInput),
            _ if cleared => anyhow::bail!("Check the original review hold."),
            _ => None,
        },
        "none" if !cleared => None,
        _ => anyhow::bail!("Resolve the task request first."),
    })
}

pub(super) fn access(db: &Connection, attempt: &str, in_progress: bool) -> Result<Option<String>> {
    let grant: Option<String> = db
        .query_row(
            "SELECT state FROM task_access_grants WHERE reserved_attempt=?1",
            [attempt],
            |r| r.get(0),
        )
        .optional()?;
    match grant.as_deref() {
        None => Ok(None),
        Some("expired") if !in_progress => Ok(None),
        Some("active") if in_progress => Ok(Some(
            task_access::check_access_binding(db, attempt)?.context("Review task access again.")?,
        )),
        _ => anyhow::bail!("Review task access again."),
    }
}

pub(super) fn publication_history(db: &Connection) -> Result<rusqlite::Statement<'_>> {
    Ok(db.prepare(
        "SELECT operation_id,request_hash,result_json,actor_key FROM operation_receipts
         WHERE actor_key=?1 AND operation_kind='pull_request_v5' ORDER BY rowid DESC LIMIT 4096",
    )?)
}

pub(super) fn next_publication(
    rows: &mut rusqlite::Rows<'_>,
) -> Result<Option<delivery::journal::Record>> {
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let raw = row.get_ref(2)?.as_str()?;
    ensure!(raw.len() <= 512 * 1024, "Check the previous publication.");
    let record: delivery::journal::Record = serde_json::from_str(raw)?;
    ensure!(
        record.sequence < 4096
            && record.id == row.get_ref(0)?.as_str()?
            && record.request == row.get_ref(1)?.as_str()?
            && record.target.task_id == row.get_ref(3)?.as_str()?,
        "Check the previous publication."
    );
    Ok(Some(record))
}

fn published(db: &Connection, s: &Source, project: &str, branch: &str) -> Result<bool> {
    let mut history = publication_history(db)?;
    let Some(record) = next_publication(&mut history.query([&s.task_id])?)? else {
        return Ok(false);
    };
    ensure!(
        record.target.project_id.as_deref() == Some(project)
            && record.target_branch == branch
            && record.reviewed_source(db, s)?,
        "Check the previous publication."
    );
    Ok(!record.proven_unpublished()
        || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=?1
         AND operation_kind='pull_request_v5' AND operation_id!=?2
         AND json_extract(result_json,'$.published') IS NOT NULL)",
            params![s.task_id, record.id],
            |r| r.get::<_, bool>(0),
        )?)
}

// Database only. The caller supplies a consistent read or the short effect transaction.
pub(super) fn read(db: &Connection, scope: &Scope, own: Option<&Command>) -> Result<Eligibility> {
    eligibility(db, scope, own, None)
}

// Read-only physical preparation for a held draft. Spending still requires
// successor::check_held inside the grant transaction.
pub(super) fn held(db: &Connection, scope: &Scope, point: &Checkpoint) -> Result<Eligibility> {
    eligibility(db, scope, None, Some(point))
}

fn eligibility(
    db: &Connection,
    scope: &Scope,
    own: Option<&Command>,
    parked: Option<&Checkpoint>,
) -> Result<Eligibility> {
    use Eligibility::Blocked;
    let Some(attempt) = scope.attempt_id.as_deref() else {
        return Ok(Blocked(Reason::ReviewSetup));
    };
    if !super::installed(db)? || !reservation::ordinary(db, &scope.task_id)? {
        return Ok(Blocked(Reason::ReviewSetup));
    }
    if workflow::start::restore_held(db)?
        || !pending(db, scope, own)?
        || operations::Application::require_mobile_settled(db, Some(&scope.task_id)).is_err()
    {
        return Ok(Blocked(Reason::CheckStatus));
    }
    if let Some(point) = parked {
        let proposal = super::current(db, point)?.context("Review the replacement.")?;
        ensure!(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM target_links l JOIN claims c ON c.task_id=l.source_task_id
               JOIN parked_claims p ON p.id=c.id WHERE l.proposal_id=?1 AND l.source_task_id=?2
               AND c.attempt_id=?3 AND l.disposition='held' AND l.consumed_attempt_id IS NULL)",
            params![proposal, scope.task_id, attempt], |r| r.get::<_, bool>(0),
        )?, "Check the held replacement.");
    } else if !progression::can_spend(db, attempt)? {
        return Ok(Blocked(Reason::ReviewReplacement));
    }
    let Some(state) = state(db, scope, parked.is_some())? else {
        return Ok(Blocked(Reason::CheckOwnership));
    };
    if let Some(reason) = busy(db, &scope.task_id, attempt)? {
        return Ok(Blocked(reason));
    }
    let Some((task, base)) = reservation::pin_binding(db, attempt)? else {
        return Ok(Blocked(Reason::ReviewSetup));
    };
    if task != scope.task_id || !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_source_heads h JOIN snapshots s ON s.id=h.snapshot_id
           AND s.attempt_id=h.attempt_id AND s.workspace_id=h.workspace_id AND s.complete=1
           AND s.kind='candidate' AND s.workspace_hash=h.candidate_hash AND s.manifest_hash=h.candidate_hash
           AND s.candidate_head=h.head AND s.snapshot_base=h.head AND s.original_base=h.base_revision
         JOIN freeze_intents f ON f.id=h.round_id AND f.kind='candidate'
         WHERE h.attempt_id=?1 AND NOT EXISTS(SELECT 1 FROM freeze_intents n
           WHERE n.attempt_id=?1 AND n.kind='candidate' AND n.rowid>f.rowid))",
        [attempt], |r| r.get::<_, bool>(0),
    )? {
        return Ok(Blocked(Reason::WaitForRound));
    }
    let Ok(prior) = hold(db, attempt, &state) else {
        return Ok(Blocked(if state.attention == "none" {
            Reason::PauseNow
        } else {
            Reason::ResolveRequest
        }));
    };
    let Some(source) = super::source(db, attempt, prior)? else {
        return Ok(Blocked(Reason::MissingHistory));
    };
    let review = if state.trip {
        if crate::trip::require_attempt_ready_state(db, attempt, None).is_err() {
            return Ok(Blocked(Reason::ReviewSetup));
        }
        let Some(proof) = review_proof(db, &source)? else {
            return Ok(Blocked(Reason::WaitForRound));
        };
        Some(proof)
    } else {
        if source.cleared || source.review.is_some() || !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM workflow_result_bindings WHERE attempt_id=?1
                AND snapshot_id=?2 AND candidate_hash=?3 AND state IN ('awaiting_human','accepted'))",
            params![attempt, source.snapshot_id, source.candidate_hash], |r| r.get::<_, bool>(0),
        )? {
            return Ok(Blocked(Reason::WaitForRound));
        }
        None
    };
    let binding = match parked {
        Some(point) => super::successor::grant::retained(db, point),
        None => access(db, attempt, state.lifecycle == "in_progress").map(|access| {
            let active = access.is_some();
            (access, active)
        }),
    };
    let Ok((access, active_access)) = binding else {
        return Ok(Blocked(Reason::ReviewSetup));
    };
    let selected = reservation::input(db, &task)?;
    ensure!(
        source.base == base && selected.as_ref().is_none_or(|input| input.commit == base),
        "Review the reserved task inputs."
    );
    let turn = review
        .as_ref()
        .and_then(|proof| proof.retirement.as_ref())
        .and_then(|retired| retired.turn.as_ref());
    let Ok(actors) = workflow::end::review_evidence(db, &task, turn) else {
        return Ok(Blocked(Reason::ResolveRequest));
    };
    let binding = json_hash(&(
        state.facts,
        state.attention.as_str(),
        state.status,
        state.lifecycle.as_str(),
        reservation::check_binding(db, attempt)?.context("Review workspace setup.")?,
        &access,
        actors,
        review.as_ref().map(|proof| &proof.binding),
    ))?;
    Ok(Eligibility::Ready(Box::new(Ready {
        published: published(db, &source, &scope.project_id, &state.branch)?,
        source,
        retirement: review.and_then(|proof| proof.retirement),
        project: scope.project_id.clone(),
        branch: state.branch,
        selected,
        trip: state.trip,
        accepted: state.lifecycle == "done",
        paused: state.attention == "paused",
        active_access,
        remote_available: state.remote_available,
        binding,
    })))
}

pub(super) fn held_grant(db: &Connection, ready: &Ready, command: &Command) -> Result<bool> {
    Ok(matches!(
        command.decision,
        Decision::Grant { .. } | Decision::SetLimit { .. }
    ) && !progression::can_spend(db, &ready.source.attempt_id)?)
}

pub(super) fn revalidate(
    db: &Connection,
    ready: &Ready,
    command: &Command,
    point: &Checkpoint,
) -> Result<()> {
    ensure!(
        !db.is_autocommit(),
        "Check the target within the current transaction."
    );
    let held_grant = held_grant(db, ready, command)?;
    let Eligibility::Ready(now) = eligibility(
        db,
        &command.target,
        Some(command),
        held_grant.then_some(point),
    )?
    else {
        anyhow::bail!("Check the task and its outstanding requests.");
    };
    let mut source = ready.source.clone();
    source.task_version = point.source.task_version;
    ensure!(
        *now == *ready
            && point.source == source
            && point.target.branch == ready.branch
            && point.selected_input_hash == ready.selected.as_ref().map(json_hash).transpose()?,
        "Task access or evidence changed. Refresh the comparison."
    );
    if let Decision::Compare { live } = command.decision {
        ensure!(
            ready.source == point.source && live == point.target.remote.is_some(),
            "Refresh the task and target."
        );
    } else {
        let id = super::current(db, point)?.context("Review the latest comparison.")?;
        let mut stmt = db.prepare(
            "SELECT request_hash,result_json FROM target_latest_comparisons
             WHERE operation_id=?1 AND state='applied'",
        )?;
        let mut rows = stmt.query([&id])?;
        let row = rows.next()?.context("Check the saved comparison.")?;
        ensure!(
            command.proposal_id.as_ref() == Some(&id)
                && comparison_receipt(row, &source, &id, &ready.project)?
                    == point.target.remote.is_some(),
            "Review the latest comparison."
        );
        if ready.retirement.is_some() {
            let (proposal, saved) = super::history::latest_comparison(db, &command.target)?
                .context("Review the latest comparison.")?;
            ensure!(
                proposal == id && saved.point() == point && saved.matches_review(&now),
                "Refresh the comparison for this closed review request."
            );
        }
    }
    if matches!(command.decision, Decision::Approve { .. }) {
        let (proposal, saved) = super::history::latest_comparison(db, &command.target)?
            .context("Review the latest comparison.")?;
        ensure!(
            command.proposal_id.as_ref() == Some(&proposal) && saved.point() == point,
            "Review the latest comparison."
        );
        ensure!(
            !super::requires_plan(db, &saved)?,
            "Review the changed instructions and plan before approval."
        );
        ensure!(
            !source.cleared
                && (!ready.trip
                    || source
                        .review
                        .is_some_and(|r| r.verdict == Verdict::Approved)),
            "Review this revision before approval."
        );
        if let Some(remote) = &point.target.remote {
            ensure!(
                matches!(&remote.target, Observation::Commit(id) if *id == point.target.local)
                    && match &remote.head {
                        Observation::Absent => !ready.published,
                        Observation::Commit(id) => *id == source.head,
                        Observation::Unknown => false,
                    },
                "Check the differences between the local and remote branches."
            );
        }
    }
    if matches!(command.decision, Decision::Link { .. }) {
        let offered = super::successor::replay(db, ready, point);
        ensure!(
            super::successor::confirms_replay(point, offered, &command.decision),
            "Refresh the task and review the replacement again."
        );
    }
    Ok(())
}
