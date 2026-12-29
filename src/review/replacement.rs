use super::{insert_review_request, ReviewDispatch};
use crate::{
    domain::{LaunchConfig, ReviewFailure, RoleKind},
    provider_compatibility::BundleSet,
    store::{json_hash, Store},
    workflow::progression,
};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize)]
pub(crate) struct Offer {
    version: u8,
    pub failed_request_id: String,
    pub reason: ReviewFailure,
    role: RoleKind,
    generation_id: String,
    session_id: String,
    transcript_epoch: String,
    settings_revision: i64,
    capability_key: String,
    profile_hash: String,
    adapter_hash: String,
    candidate_hash: String,
    snapshot_id: String,
    plan_hash: String,
    checks_revision: i64,
    pub handoff_hash: String,
    prompt_hash: String,
    scope_hash: String,
    dedicated: bool,
    repair_round: i64,
    remaining: i64,
    pub consent_hash: String,
}

#[derive(Serialize)]
pub(crate) struct ReplacementReceipt {
    pub version: u8,
    pub outcome: &'static str,
    pub request_id: String,
    pub replacement: Offer,
}

impl Offer {
    pub fn gate(&self) -> &'static str {
        if self.dedicated {
            "final_repair"
        } else if self.role == RoleKind::FinalReviewer {
            "final_review"
        } else {
            "code_review"
        }
    }
}

// Capture the authority at the original reservation. A later inspection must not
// turn a changed task, approval, check set or checkout into a new handoff.
pub(super) fn scope_hash(db: &Connection, attempt: &str, kind: &str) -> Result<Option<String>> {
    if !matches!(kind, "code" | "final") {
        return Ok(None);
    }
    let scope: Option<String> = db.query_row(
        "SELECT json_array(t.id,t.project_id,t.title,t.description,t.acceptance_criteria_json,
            t.role_overrides_json,t.knowledge_selection_json,t.knowledge_preparation_json,
            a.id,a.context_id,a.plan_hash,a.plan_approved_at,a.configuration_revision,
            a.scope_hash,a.configuration_hash,a.base_revision,a.final_repair_round,
            a.workflow_version,a.workflow_hash,a.upstream_source_hash,a.overlay_hash,
            plan.id,plan.approved_at,plan.implementation_authorized_at,plan.plan_json,
            plan.reviewed_at,plan.review_request_id,plan.verification_hash,plan.ownership_hash,
            plan.criteria_hash,plan.conformance_hash,plan.explorer_decision_id,
            c.id,c.repository_identity,c.separate_workspace,w.id,w.path,w.policy_json,
            rs.id,rs.config_json,a.manager_conformance_revision,
            s.id,s.manifest_hash,s.original_base,s.candidate_head,s.source_role_generation_id,s.source_settings_revision,
            (SELECT id FROM freeze_intents WHERE attempt_id=a.id AND result_snapshot_id=s.id
                AND state='complete' AND kind='candidate' ORDER BY rowid DESC LIMIT 1),
            p.role,p.profile_hash,p.adapter_hash,p.project_config_revision_id,p.project_configuration_hash,
            p.settings_revision,p.activation_id,COALESCE(p.capability_id,p.first_use_id),p.capability_key,p.capability_proof_hash,
            a.selected_checks_revision,
            (SELECT json_group_array(json_array(check_id,required,selected_by_generation_id))
                FROM trip_selected_checks WHERE attempt_id=a.id AND revision=a.selected_checks_revision),
            (SELECT json_group_array(json_array(id,check_id,candidate_hash,status,exit_code,inputs_hash,
                selected_check_revision,check_suite_version,finished_at,freshness_state,evidence_json))
                FROM check_runs WHERE attempt_id=a.id),
            approval.id,approval.candidate_hash,approval.session_id,approval.role_generation_id,
            approval.verdict,approval.delivery_state,f.final_request_id,f.final_result_id,
            f.approved_code_request_id,f.prior_candidate_hash,f.rejected_code_result_id,
            (SELECT json_group_array(json_array(rr.id,rr.session_id,rr.role_generation_id,rr.outcome,
                rr.summary,rr.evidence_json,rr.metadata_json,rr.consumed_at))
               FROM role_results rr WHERE rr.id IN (f.final_result_id,f.rejected_code_result_id)
                  OR (rr.session_id=approval.session_id AND json_extract(rr.metadata_json,'$.review_request_id')=approval.id)))
         FROM attempts a JOIN tasks t ON t.id=a.task_id
         JOIN projects project ON project.id=t.project_id
         JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
           AND c.repository_identity=project.repository_identity
         JOIN workspaces w ON w.attempt_id=a.id AND w.state='ready' AND w.base_revision=a.base_revision
           AND w.repository_identity=c.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
         JOIN snapshots s ON s.attempt_id=a.id AND s.workspace_id=w.id AND s.kind='candidate'
           AND s.complete=1 AND s.manifest_hash=a.candidate_hash AND s.workspace_hash=s.manifest_hash
           AND s.original_base=a.base_revision AND s.snapshot_base=s.candidate_head
         JOIN trip_structured_plans plan ON plan.id=a.structured_plan_id AND plan.attempt_id=a.id
           AND plan.plan_hash=a.plan_hash AND plan.workflow_id=a.workflow_version AND plan.approved_at IS NOT NULL
           AND plan.implementation_authorized_at IS NOT NULL
         JOIN trip_attempt_profiles p ON p.attempt_id=a.id
           AND p.role=CASE ?2 WHEN 'code' THEN 'code_reviewer' ELSE 'final_verifier' END
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=p.role AND rs.revision=p.settings_revision
         JOIN trip_project_state project_state ON project_state.project_id=t.project_id
           AND project_state.active_config_revision_id=p.project_config_revision_id
           AND plan.profile_revision_id=p.project_config_revision_id
         LEFT JOIN final_repair_rechecks f ON f.attempt_id=a.id AND ?2='code'
         LEFT JOIN review_requests approval ON approval.attempt_id=a.id AND approval.review_kind='code'
           AND approval.id=CASE WHEN ?2='final' THEN (SELECT id FROM review_requests
             WHERE attempt_id=a.id AND review_kind='code' AND delivery_state='finished'
             ORDER BY rowid DESC LIMIT 1) ELSE f.approved_code_request_id END
         WHERE a.id=?1 AND a.plan_approved_at IS NOT NULL AND a.accepted_snapshot_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM role_settings newer WHERE newer.task_id=t.id AND newer.role=p.role
             AND newer.revision>p.settings_revision)
           AND (f.attempt_id IS NULL OR (
             EXISTS(SELECT 1 FROM review_requests rejected JOIN role_results rr
               ON rr.session_id=rejected.session_id AND rr.role_generation_id=rejected.role_generation_id
               AND rr.id=COALESCE(f.rejected_code_result_id,f.final_result_id)
               AND rr.outcome=rejected.verdict AND rr.consumed_at IS NOT NULL
               AND json_extract(rr.metadata_json,'$.review_request_id')=rejected.id
               AND json_extract(rr.metadata_json,'$.candidate_hash')=rejected.candidate_hash
               WHERE rejected.id=COALESCE(f.rejected_code_request_id,f.final_request_id)
                 AND rejected.attempt_id=a.id AND rejected.delivery_state='finished'
                 AND rejected.verdict IN ('request_changes','needs_rework')
                 AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id))))
           AND ((?2='code' AND a.final_repair_round=0) OR
             (approval.verdict='approved' AND approval.delivery_state='finished'
               AND approval.candidate_hash=COALESCE(f.prior_candidate_hash,a.candidate_hash)
               AND EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=approval.session_id
                 AND rr.role_generation_id=approval.role_generation_id AND rr.outcome='approved'
                 AND rr.consumed_at IS NOT NULL AND json_extract(rr.metadata_json,'$.review_request_id')=approval.id
                 AND json_extract(rr.metadata_json,'$.review_kind')='code'
                 AND json_extract(rr.metadata_json,'$.candidate_hash')=approval.candidate_hash
                 AND NOT EXISTS(SELECT 1 FROM role_result_supersessions x WHERE x.role_result_id=rr.id))))",
        params![attempt,kind], |row| row.get(0),
    ).optional()?;
    scope.as_ref().map(json_hash).transpose()
}

fn frozen_request(db: &Connection, request: &str) -> Result<ReviewDispatch> {
    let (attempt_id, kind, candidate_hash, prompt, prompt_hash, raw, handoff_hash):
        (String,String,String,String,String,String,String) = db.query_row(
        "SELECT attempt_id,review_kind,candidate_hash,prompt_text,prompt_hash,handoff_json,handoff_hash
         FROM review_requests WHERE id=?1 AND length(CAST(prompt_text AS BLOB))<=262144
           AND length(CAST(handoff_json AS BLOB))<=262144",
        [request], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)),
    )?;
    let handoff: Value = serde_json::from_str(&raw)?;
    ensure!(
        !prompt.trim().is_empty()
            && handoff.is_object()
            && json_hash(&prompt)? == prompt_hash
            && json_hash(&handoff)? == handoff_hash,
        "The saved review handoff changed."
    );
    let role = match kind.as_str() {
        "code" => RoleKind::CodeReviewer,
        "final" => RoleKind::FinalReviewer,
        _ => bail!("Only a code or final review can be replaced."),
    };
    Ok(ReviewDispatch {
        request_id: request.into(),
        attempt_id,
        role,
        candidate_hash,
        prompt,
        handoff,
        state: "reserved".into(),
    })
}

pub(crate) fn offer(db: &Connection, bundles: &BundleSet, v: &Value) -> Result<Option<Offer>> {
    let latest = &v["latest_review"];
    let Some(request) = latest["id"].as_str() else {
        return Ok(None);
    };
    if v["live"] != 1
        || v["current_policy"] != true
        || !v["blocker"].is_null()
        || !matches!(
            v["attention"].as_str(),
            Some("none" | "needs_input" | "needs_review_budget" | "resume_failed")
        )
        || !matches!(v["status"].as_str(), Some("running" | "needs_input"))
        || !latest["verdict"].is_null()
        || latest["candidate_hash"] != v["candidate_hash"]
        || latest["candidate_hash"] != v["candidate"]["manifest_hash"]
        || !matches!(latest["kind"].as_str(), Some("code" | "final"))
        || v["pending_plan_revision"] == true
        || (v["unanswered_request"] != request
            && !matches!(
                latest["delivery_state"].as_str(),
                Some("abandoned" | "failed")
            ))
    {
        return Ok(None);
    }
    let attempt = v["attempt_id"].as_str().context("Missing review attempt")?;
    if crate::delivery::round::require(db, attempt).is_err()
        || !progression::has_capacity(db, attempt, 1)?
    {
        return Ok(None);
    }
    let row: Option<(Offer, String, String)> = db.query_row(
        "SELECT r.id,g.role,g.id,s.id,s.transcript_epoch,r.settings_revision,s.capability_key,
             r.candidate_hash,snap.id,a.plan_hash,a.selected_checks_revision,r.handoff_hash,
             r.prompt_hash,r.review_scope_hash,f.closed_reason,a.final_repair_round,
             b.remaining,s.launch_config_json,s.invocation_input_json,
             p.profile_hash,p.adapter_hash
         FROM review_requests r JOIN attempts a ON a.id=r.attempt_id JOIN tasks t ON t.id=a.task_id
         JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=a.id AND g.status='exited'
           AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer' WHEN 'final' THEN 'final_verifier' END
           AND g.config_revision=r.settings_revision
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.effective_generation_id=g.id
           AND rs.revision=g.config_revision
         JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.provider=g.provider
           AND s.status='exited' AND s.validation_cell IS NULL AND s.setup_permit_id IS NULL
           AND length(s.transcript_epoch)>0 AND json_valid(s.launch_config_json)
           AND CASE WHEN json_valid(s.exit_json) THEN json_extract(s.exit_json,'$.process_group_quiescent')=1 END
           AND CASE WHEN json_valid(s.invocation_input_json) THEN json_extract(s.invocation_input_json,'$.review_request_id')=r.id END
         JOIN trip_attempt_profiles p ON p.attempt_id=a.id AND p.role=g.role
           AND p.settings_revision=r.settings_revision AND p.capability_key=s.capability_key
         JOIN snapshots snap ON snap.id=?3 AND snap.attempt_id=a.id AND snap.manifest_hash=r.candidate_hash
           AND snap.source_role_generation_id IS NOT g.id
         JOIN (SELECT attempt_id,review_kind,initial_left+extension_left+followup AS remaining
               FROM trip_review_balances) b ON b.attempt_id=a.id AND b.review_kind=r.review_kind
         LEFT JOIN final_repair_rechecks f ON f.attempt_id=a.id AND f.review_request_id=r.id
         WHERE r.id=?1 AND a.id=?2 AND r.budget_spent_at IS NOT NULL AND r.verdict IS NULL
           AND t.lifecycle='in_progress' AND a.plan_hash IS NOT NULL
           AND r.review_scope_hash IS NOT NULL AND r.ambiguity_state='none'
           AND ((f.state='closed' AND f.closed_reason IN ('reviewer_exited_without_result','delivery_failed')
             AND f.verdict IS NULL AND f.spent_at IS NOT NULL AND a.phase='needs_input'
             AND t.attention='needs_input'
             AND f.plan_hash=a.plan_hash AND f.configuration_hash IS a.configuration_hash
             AND f.task_id=t.id AND f.candidate_snapshot_id=snap.id AND f.candidate_hash=r.candidate_hash
             AND f.reviewer_generation_id=g.id AND f.reviewer_session_id=s.id
             AND f.reviewer_settings_revision=r.settings_revision AND f.reviewer_profile_hash=p.profile_hash
             AND EXISTS(SELECT 1 FROM trip_recheck_lineage pin WHERE pin.operation_id=f.operation_id
               AND ((r.replacement_operation=f.operation_id AND s.resume_count=0 AND s.transcript_epoch=pin.prior_epoch)
                 OR (r.replacement_of IS NULL AND s.native_session_id=pin.native_session_id
                   AND EXISTS(SELECT 1 FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
                     WHERE m.request_id=r.id AND m.dedicated=1 AND i.session_id=s.id AND i.state='exited'
                       AND i.prior_transcript_epoch=pin.prior_epoch AND i.transcript_epoch=s.transcript_epoch
                       AND i.resume_ordinal=s.resume_count))))
             AND (r.delivery_state='abandoned' OR (f.closed_reason='delivery_failed' AND r.delivery_state='failed'))
             AND a.final_repair_round>0)
           OR (f.review_request_id IS NULL AND (r.review_kind='final' OR a.final_repair_round=0)
             AND a.phase=r.review_kind||'_review' AND b.remaining>0
             AND (r.delivery_state='delivered' OR (r.delivery_state='abandoned' AND EXISTS(
               SELECT 1 FROM trip_progression_decisions d WHERE d.attempt_id=a.id AND d.action='retire'
                 AND json_extract(d.detail_json,'$.latest_review.id')=r.id
                 AND json_extract(d.detail_json,'$.effect.outcome')='review_retired')))))
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
             AND (json_extract(rr.metadata_json,'$.review_request_id')=r.id OR rr.consumed_at IS NULL))
           AND NOT EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=s.id
             AND i.state NOT IN ('exited','proven_nondelivery'))
           AND NOT EXISTS(SELECT 1 FROM sessions other JOIN role_generations og ON og.id=other.role_generation_id
             WHERE og.attempt_id=a.id AND other.id!=s.id AND (og.id=g.id OR
               (other.provider=s.provider AND other.native_session_id=s.native_session_id AND s.native_session_id!='')))
           AND NOT EXISTS(SELECT 1 FROM execution_bindings e WHERE e.role_generation_id=g.id)
           AND NOT EXISTS(SELECT 1 FROM role_generations newer WHERE newer.attempt_id=a.id
             AND newer.role=g.role AND newer.generation>g.generation)
           AND NOT EXISTS(SELECT 1 FROM review_requests other WHERE other.replacement_of=r.id
             OR (other.attempt_id=a.id AND other.id!=r.id AND other.delivery_state IN
                 ('reserved','launching','delivered','ambiguous')))",
        params![request,attempt,v["candidate"]["snapshot_id"].as_str()], |r| {
            let closed: Option<String> = r.get(14)?;
            Ok((Offer {
                version:1, failed_request_id:r.get(0)?,
                reason: if closed.as_deref()==Some("delivery_failed") {
                    ReviewFailure::DeliveryFailed
                } else {
                    ReviewFailure::ReviewerExitedWithoutResult
                },
                role: if r.get::<_,String>(1)?=="code_reviewer" {
                    RoleKind::CodeReviewer
                } else {
                    RoleKind::FinalReviewer
                },
                generation_id:r.get(2)?, session_id:r.get(3)?, transcript_epoch:r.get(4)?,
                settings_revision:r.get(5)?, capability_key:r.get(6)?, candidate_hash:r.get(7)?,
                snapshot_id:r.get(8)?, plan_hash:r.get(9)?, checks_revision:r.get(10)?,
                handoff_hash:r.get(11)?, prompt_hash:r.get(12)?, scope_hash:r.get(13)?,
                dedicated:closed.is_some(), repair_round:r.get(15)?,
                remaining:if closed.is_some() { 1 } else { r.get(16)? },
                profile_hash:r.get(19)?, adapter_hash:r.get(20)?,
                consent_hash:String::new(),
            },r.get(17)?,r.get(18)?))
        },
    ).optional()?;
    let Some((mut offer, launch, input)) = row else {
        return Ok(None);
    };
    let kind = latest["kind"].as_str().context("Missing review kind")?;
    let profile_current = match crate::trip::first_use::session_binding(db, &offer.session_id)? {
        Some(id) => {
            crate::trip::first_use::require_bound_session(db, &offer.session_id, &id, bundles)
                .is_ok()
        }
        None => {
            crate::store::session_capability_is_current_in(db, &offer.session_id, Some(bundles))?
        }
    };
    if scope_hash(db, attempt, kind)?.as_ref() != Some(&offer.scope_hash) || !profile_current {
        return Ok(None);
    }
    let Ok(launch) = serde_json::from_str::<LaunchConfig>(&launch) else {
        return Ok(None);
    };
    let Ok(input) = serde_json::from_str::<Value>(&input) else {
        return Ok(None);
    };
    let Ok(dispatch) = frozen_request(db, request) else {
        return Ok(None);
    };
    if dispatch.role != offer.role
        || input["prompt"] != dispatch.invocation_prompt()
        || Store::validate_resume_provenance_in(db, &offer.session_id, &input).is_err()
        || crate::trip::require_attempt_ready(db, attempt, None).is_err()
        || crate::trip::require_attempt_profile_launch_with_bundles(
            db,
            attempt,
            offer.role,
            offer.settings_revision,
            &launch,
            bundles,
        )
        .is_err()
    {
        return Ok(None);
    }
    offer.consent_hash = json_hash(&(&offer, v))?;
    Ok(Some(offer))
}

pub(crate) fn reserve(
    db: &Connection,
    offer: &Offer,
    operation: &str,
    now: &str,
) -> Result<String> {
    let failed = &offer.failed_request_id;
    let old = frozen_request(db, failed)?;
    crate::delivery::target::gate::ordinary(
        db,
        &old.attempt_id,
        crate::delivery::target::gate::Step::FreshWork,
    )?;
    crate::delivery::round::require(db, &old.attempt_id)?;
    ensure!(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM trip_recheck_lineage WHERE operation_id=?1)",
            [operation],
            |r| r.get::<_, bool>(0),
        )?,
        "This operation ID already identifies a dedicated recheck."
    );
    if !offer.dedicated {
        db.execute(
            "UPDATE review_requests SET delivery_state='abandoned',updated_at=?1
             WHERE id=?2 AND delivery_state='delivered' AND verdict IS NULL",
            params![now, failed],
        )?;
    }
    let kind = if old.role == RoleKind::CodeReviewer {
        "code"
    } else {
        "final"
    };
    let id = insert_review_request(
        db,
        &old.attempt_id,
        kind,
        &old.candidate_hash,
        &old.prompt,
        &old.handoff,
        now,
    )?;
    ensure!(
        db.execute(
            "UPDATE review_requests SET replacement_of=?1,replacement_operation=?2
         WHERE id=?3 AND review_scope_hash=?4",
            params![failed, operation, id, offer.scope_hash],
        )? == 1,
        "The failed review scope changed."
    );
    db.execute(
        "UPDATE attempts SET phase=?1,status='running',updated_at=?2 WHERE id=?3",
        params![format!("{kind}_review"), now, old.attempt_id],
    )?;
    db.execute(
        "UPDATE tasks SET attention='none' WHERE id=(SELECT task_id FROM attempts WHERE id=?1)",
        [&old.attempt_id],
    )?;
    crate::operations::target_admission::bind_replacement(db, &old.attempt_id, &id)?;
    Ok(id)
}

// The retired receipt stays intact until the new session and generation exist.
// Validate the exact consent again in the same transaction that links them.
pub(super) fn bind(
    db: &Connection,
    bundles: &BundleSet,
    request: &str,
    session: &str,
    generation: &str,
    revision: i64,
    now: &str,
) -> Result<()> {
    let dispatch = frozen_request(db, request)?;
    let (operation, raw, epoch, scope): (String,String,String,String) = db.query_row(
        "SELECT d.operation_id,json_extract(d.detail_json,'$.effect.replacement'),
                s.transcript_epoch,r.review_scope_hash
         FROM review_requests r JOIN review_requests old ON old.id=r.replacement_of
           AND old.attempt_id=r.attempt_id AND old.review_kind=r.review_kind
           AND old.candidate_hash=r.candidate_hash AND old.verdict IS NULL
           AND old.delivery_state IN ('abandoned','failed') AND old.ambiguity_state='none'
           AND old.review_scope_hash=r.review_scope_hash
           AND old.prompt_hash=r.prompt_hash AND old.handoff_hash=r.handoff_hash
         JOIN attempts a ON a.id=r.attempt_id AND a.candidate_hash=r.candidate_hash
           AND a.phase=r.review_kind||'_review' AND a.status='running'
         JOIN tasks t ON t.id=a.task_id AND t.attention='none' AND t.lifecycle='in_progress'
           AND t.archived_at IS NULL
         JOIN trip_progression_decisions d ON d.operation_id=r.replacement_operation
           AND d.action='replace_reviewer' AND d.task_id=t.id AND d.attempt_id=a.id
           AND json_extract(d.detail_json,'$.effect.request_id')=r.id
           AND json_extract(d.detail_json,'$.effect.replacement.failed_request_id')=old.id
           AND json_extract(d.detail_json,'$.effect.replacement.handoff_hash')=r.handoff_hash
           AND json_extract(d.detail_json,'$.effect.replacement.prompt_hash')=r.prompt_hash
           AND json_extract(d.detail_json,'$.decision.expected_version')+1=t.version
         JOIN role_generations g ON g.id=?3 AND g.role=?5 AND g.attempt_id=a.id
           AND g.status='launch_reserved' AND g.config_revision=?4 AND g.id!=old.role_generation_id
         JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.revision=?4
           AND rs.effective_generation_id=old.role_generation_id
         JOIN sessions s ON s.id=?2 AND s.role_generation_id=g.id AND s.id!=old.session_id
           AND s.status='launch_reserved' AND s.resume_count=0 AND s.native_session_id IS NULL
           AND s.validation_cell IS NULL AND s.setup_permit_id IS NULL
           AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
           AND json_extract(s.invocation_input_json,'$.prompt')=?6
         JOIN sessions prior ON prior.id=old.session_id AND prior.role_generation_id=old.role_generation_id
           AND prior.status='exited' AND json_extract(prior.exit_json,'$.process_group_quiescent')=1
           AND prior.capability_key=s.capability_key AND prior.provider=s.provider
           AND s.capability_key=json_extract(d.detail_json,'$.effect.replacement.capability_key')
           AND prior.transcript_epoch!=s.transcript_epoch
           AND prior.transcript_epoch=json_extract(d.detail_json,'$.effect.replacement.transcript_epoch')
           AND prior.id=json_extract(d.detail_json,'$.effect.replacement.session_id')
           AND prior.role_generation_id=json_extract(d.detail_json,'$.effect.replacement.generation_id')
         WHERE r.id=?1 AND r.delivery_state='reserved' AND r.session_id IS NULL
           AND r.role_generation_id IS NULL AND r.budget_spent_at IS NULL
           AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
           AND NOT EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=old.session_id
             AND (json_extract(rr.metadata_json,'$.review_request_id')=old.id OR rr.consumed_at IS NULL))
           AND NOT EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=old.session_id
             AND i.state NOT IN ('exited','proven_nondelivery'))
           AND NOT EXISTS(SELECT 1 FROM execution_bindings e WHERE e.role_generation_id=g.id)",
        params![request,session,generation,revision,dispatch.role.to_string(),dispatch.invocation_prompt()],
        |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?.context("This reviewer replacement no longer matches its authorized launch.")?;
    let offer: Offer = serde_json::from_str(&raw)?;
    let attempt = &dispatch.attempt_id;
    let kind = if dispatch.role == RoleKind::CodeReviewer {
        "code"
    } else {
        "final"
    };
    ensure!(
        offer.version == 1
            && offer.role == dispatch.role
            && offer.settings_revision == revision
            && offer.scope_hash == scope
            && offer.candidate_hash == dispatch.candidate_hash
            && scope_hash(db, attempt, kind)?.as_ref() == Some(&scope)
            && crate::store::session_capability_is_current_in(db, session, Some(bundles))?
            && progression::has_capacity(db, attempt, 0)?,
        "The approved reviewer, candidate or task limit changed."
    );
    if !offer.dedicated {
        // This request already occupies one ordinary reservation. Binding it needs
        // coverage for committed calls, including this one, even at zero remaining.
        ensure!(
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM trip_review_balances WHERE attempt_id=?1 AND review_kind=?2
                   AND spent<committed AND committed<=initial_allowance+extension_allowance
                   AND ordinary_used<=initial_allowance+transferable)",
                params![attempt, kind],
                |r| r.get::<_, bool>(0),
            )?,
            "The reserved review is no longer covered. Refresh the task and check its allowance."
        );
        return Ok(());
    }
    let reason = match offer.reason {
        ReviewFailure::ReviewerExitedWithoutResult => "reviewer_exited_without_result",
        ReviewFailure::DeliveryFailed => "delivery_failed",
    };
    super::archive_repair(db, attempt, offer.repair_round)?;
    ensure!(db.execute(
        "INSERT INTO final_repair_rechecks(attempt_id,task_id,provenance_kind,operation_id,
          request_hash,authorized_task_version,plan_hash,configuration_hash,approved_code_request_id,
          prior_candidate_hash,final_request_id,final_result_id,rejected_code_request_id,rejected_code_result_id,
          reviewer_generation_id,reviewer_session_id,reviewer_settings_revision,reviewer_profile_hash,
          detail_json,state,candidate_hash,candidate_snapshot_id,review_request_id,created_at,updated_at)
         SELECT f.attempt_id,f.task_id,f.provenance_kind,?1,?2,t.version,f.plan_hash,f.configuration_hash,
           f.approved_code_request_id,f.prior_candidate_hash,f.final_request_id,f.final_result_id,
           f.rejected_code_request_id,f.rejected_code_result_id,?3,?4,f.reviewer_settings_revision,
           f.reviewer_profile_hash,json_set(f.detail_json,'$.replacement_of',f.review_request_id,
             '$.reviewer_epoch',?5,'$.replacement_generation_id',?3,'$.replacement_session_id',?4),
           'reserved',f.candidate_hash,f.candidate_snapshot_id,?6,?7,?7
         FROM trip_repair_history f JOIN tasks t ON t.id=f.task_id
         WHERE f.attempt_id=?8 AND f.review_request_id=?9 AND f.cycle=?10 AND f.state='closed'
           AND f.verdict IS NULL AND f.closed_reason=?14 AND f.reviewer_profile_hash=?15
           AND f.reviewer_generation_id=?11 AND f.reviewer_session_id=?12 AND f.candidate_snapshot_id=?13",
        params![operation,offer.consent_hash,generation,session,epoch,request,now,attempt,
            offer.failed_request_id,offer.repair_round,offer.generation_id,offer.session_id,offer.snapshot_id,
            reason,offer.profile_hash],
    )? == 1, "The original recheck was no longer eligible.");
    db.execute(
        "INSERT INTO trip_recheck_lineage(operation_id,prior_epoch) VALUES(?1,?2)",
        params![operation, epoch],
    )?;
    Ok(())
}

pub(crate) fn pending(
    db: &Connection,
    attempt: &str,
    kind: &str,
) -> Result<Option<ReviewDispatch>> {
    let id: Option<String> = db
        .query_row(
            "SELECT id FROM review_requests WHERE attempt_id=?1 AND review_kind=?2
           AND replacement_of IS NOT NULL AND delivery_state='reserved' AND session_id IS NULL",
            params![attempt, kind],
            |r| r.get(0),
        )
        .optional()?;
    id.map(|id| frozen_request(db, &id)).transpose()
}

pub(crate) fn check_dispatch(
    db: &Connection,
    bundles: &BundleSet,
    request: &ReviewDispatch,
    artifacts: &std::path::Path,
) -> Result<()> {
    let Some((kind, scope, version)) = db.query_row(
        "SELECT r.review_kind,r.review_scope_hash,json_extract(d.detail_json,'$.decision.expected_version')
         FROM review_requests r LEFT JOIN trip_progression_decisions d ON d.operation_id=r.replacement_operation
         WHERE r.id=?1 AND r.replacement_of IS NOT NULL",
        [&request.request_id],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?)),
    ).optional()? else {
        return Ok(());
    };
    let attempt = &request.attempt_id;
    let view = progression::projection(db, attempt, bundles)?;
    let saved = pending(db, attempt, &kind)?.context("The replacement is no longer pending.")?;
    ensure!(
        saved.request_id == request.request_id
            && saved.role == request.role
            && saved.invocation_prompt() == request.invocation_prompt()
            && view["unlaunched_request"] == request.request_id
            && view["live"] == 1
            && view["current_policy"] == true
            && view["blocker"].is_null()
            && view["expected_version"]
                .as_i64()
                .and_then(|v| v.checked_sub(1))
                == Some(version)
            && scope_hash(db, attempt, &kind)?.as_ref() == Some(&scope)
            && progression::has_capacity(db, attempt, 0)?,
        "The authorized replacement or its frozen review changed."
    );
    progression::checked_source(db, &view, artifacts, false)?;
    Ok(())
}

pub(crate) fn require_independent_reviewer(
    db: &Connection,
    bundles: &BundleSet,
    attempt: &str,
    kind: &str,
    request: &str,
) -> Result<()> {
    let Some((scope, session, independent)) = db.query_row(
        "SELECT r.review_scope_hash,r.session_id,EXISTS(
            SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
             JOIN review_requests old ON old.id=r.replacement_of
             JOIN trip_progression_decisions d ON d.operation_id=r.replacement_operation
              AND json_extract(d.detail_json,'$.effect.request_id')=r.id
              AND json_extract(d.detail_json,'$.effect.replacement.scope_hash')=r.review_scope_hash
              AND json_extract(d.detail_json,'$.effect.replacement.capability_key')=s.capability_key
            WHERE s.id=r.session_id AND g.id=r.role_generation_id AND g.attempt_id=r.attempt_id
              AND old.session_id!=s.id AND old.role_generation_id!=g.id AND old.verdict IS NULL
              AND g.role=CASE r.review_kind WHEN 'code' THEN 'code_reviewer' ELSE 'final_verifier' END
              AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
              AND length(trim(s.native_session_id))>0
              AND NOT EXISTS(SELECT 1 FROM sessions prior JOIN role_generations pg ON pg.id=prior.role_generation_id
                WHERE pg.attempt_id=g.attempt_id AND prior.id!=s.id AND prior.provider=s.provider
                  AND prior.native_session_id=s.native_session_id))
         FROM review_requests r WHERE r.id=?1 AND r.replacement_of IS NOT NULL",
        [request], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?)),
    ).optional()? else {
        return Ok(());
    };
    ensure!(
        independent
            && scope_hash(db, attempt, kind)?.as_ref() == Some(&scope)
            && crate::store::session_capability_is_current_in(db, &session, Some(bundles))?,
        "The replacement reviewer lost independence or its original review authority."
    );
    Ok(())
}

pub(super) fn linked_recheck(db: &Connection, request: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM review_requests r
         JOIN final_repair_rechecks f ON f.review_request_id=r.id AND f.operation_id=r.replacement_operation
         JOIN trip_repair_history old ON old.review_request_id=r.replacement_of AND old.attempt_id=f.attempt_id
           AND old.candidate_snapshot_id=f.candidate_snapshot_id AND old.candidate_hash=f.candidate_hash
           AND old.verdict IS NULL AND old.state='closed'
         JOIN trip_recheck_lineage pin ON pin.operation_id=f.operation_id
         JOIN sessions s ON s.id=f.reviewer_session_id AND s.role_generation_id=f.reviewer_generation_id
           AND s.id!=old.reviewer_session_id AND s.role_generation_id!=old.reviewer_generation_id
           AND s.resume_count=0 AND s.transcript_epoch=pin.prior_epoch
           AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
         WHERE r.id=?1 AND r.session_id=s.id AND r.role_generation_id=s.role_generation_id
           AND r.settings_revision=f.reviewer_settings_revision AND r.attempt_id=f.attempt_id
           AND r.delivery_state IN ('launching','delivered','ambiguous')
           AND json_extract(f.detail_json,'$.replacement_of')=r.replacement_of
           AND json_extract(f.detail_json,'$.replacement_session_id')=s.id
           AND json_extract(f.detail_json,'$.replacement_generation_id')=s.role_generation_id
           AND NOT EXISTS(SELECT 1 FROM sessions prior JOIN role_generations g ON g.id=prior.role_generation_id
             WHERE g.attempt_id=r.attempt_id AND prior.id!=s.id AND prior.provider=s.provider
               AND prior.native_session_id=s.native_session_id AND s.native_session_id!=''))",
        [request], |r|r.get(0),
    )?)
}
