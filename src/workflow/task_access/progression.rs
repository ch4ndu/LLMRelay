use super::terms::has_open_hold;
use super::{attached, checked_scope, json_hash, LimitedAccess, WorkspaceSource};
use crate::delivery::target::gate;
use crate::domain::RoleKind;
use crate::operations::Application;
use crate::provider_compatibility::BundleSet;
use crate::workflow::progression;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanStep {
    Revision,
    Approval,
    Implementation,
}

#[derive(PartialEq, Eq)]
pub(crate) struct PlanAuthority {
    grant: String,
    review: Option<Review>,
}

#[derive(PartialEq, Eq)]
struct Review {
    access: String,
    snapshot: String,
    request: String,
    result: String,
    hash: String,
}

impl PlanAuthority {
    pub(crate) fn select(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        plan: &str,
        step: PlanStep,
    ) -> Result<Option<Self>> {
        Self::read(
            db,
            bundles,
            attempt,
            plan,
            step,
            WorkspaceSource::Review(None),
        )
    }

    fn read(
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        plan: &str,
        step: PlanStep,
        source: WorkspaceSource<'_>,
    ) -> Result<Option<Self>> {
        if !LimitedAccess::linked(db, attempt)? {
            let Some(grant) = checked_scope(db, attempt, true, source)? else {
                return Ok(None);
            };
            return Ok(Some(Self {
                grant,
                review: None,
            }));
        }
        let Some(access) = attached(db, bundles, attempt, source, true)? else {
            return Ok(None);
        };
        let Some(grant) = access.progression_grant() else {
            return Ok(None);
        };
        if progression::waived(db, attempt, "plan_review", plan)?
            || progression::ordinary_correction_held(db, attempt, "plan")?
            || (step == PlanStep::Revision
                && gate::poll(db, attempt, gate::Step::FreshWork) != gate::Status::Ordinary)
            || crate::store::failure_stop_fence(db, attempt)?.is_some()
            || crate::store::provider_failure_hold_in_attempt(db, attempt)?.is_some()
        {
            return Ok(None);
        }
        let Some(review) = Review::current(db, attempt, plan, step, &access)? else {
            return Ok(None);
        };
        if step == PlanStep::Implementation && !review.approved(db, attempt, grant)? {
            return Ok(None);
        }
        Ok(Some(Self {
            grant: grant.into(),
            review: Some(review),
        }))
    }

    /// Describes the service's next plan step from saved evidence. It carries no authority.
    pub(super) fn expected(db: &Connection, bundles: &BundleSet, attempt: &str) -> Result<bool> {
        let Some((phase, plan)) = db
            .query_row(
                "SELECT phase,plan_hash FROM attempts a WHERE id=?1 AND plan_hash IS NOT NULL
                   AND phase IN ('awaiting_plan_approval','awaiting_implementation_authorization')
                   AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
                     AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
                   AND NOT EXISTS(SELECT 1 FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
                     WHERE g.attempt_id=a.id AND r.outcome IN ('blocked','needs_input','plan_ready')
                       AND r.consumed_at IS NULL
                       AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=r.id))",
                [attempt],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(false);
        };
        if has_open_hold(db, attempt)?
            || !crate::workflow::unsettled_effects(db, attempt)?.is_empty()
            || crate::delivery::round::unfinished(db, attempt)?
        {
            return Ok(false);
        }
        crate::trip::require_attempt_ready_state(db, attempt, None)?;
        let step = if phase == "awaiting_plan_approval" {
            PlanStep::Approval
        } else {
            PlanStep::Implementation
        };
        let authority = Self::read(
            db,
            bundles,
            attempt,
            &plan,
            step,
            WorkspaceSource::PendingStart,
        )?;
        // Full access records no review evidence, so its step stays unconfirmed here.
        Ok(authority.is_some_and(|authority| authority.review.is_some()))
    }

    pub(crate) fn inspect(&self, app: &Application) -> Result<()> {
        if let Some(review) = &self.review {
            ensure!(
                app.reviews.verify(&review.snapshot)?,
                "The saved plan changed. Review the task."
            );
        }
        Ok(())
    }

    pub(crate) fn current(
        &self,
        db: &Connection,
        bundles: &BundleSet,
        attempt: &str,
        plan: &str,
        step: PlanStep,
    ) -> Result<bool> {
        let current = Self::read(
            db,
            bundles,
            attempt,
            plan,
            step,
            WorkspaceSource::PendingStart,
        )?;
        Ok(current.as_ref() == Some(self))
    }

    pub(crate) fn grant(&self) -> &str {
        &self.grant
    }

    pub(crate) fn matches_result(&self, request: &str, result: &str) -> bool {
        self.review
            .as_ref()
            .is_none_or(|review| review.request == request && review.result == result)
    }

    pub(crate) fn record(&self, detail: &mut Value) {
        if let Some(review) = &self.review {
            detail["reviewed_trip"] = json!({
                "request_id":review.request,"result_id":review.result,
                "review_hash":review.hash,"access_binding":review.access
            });
        }
    }
}

impl Review {
    fn current(
        db: &Connection,
        attempt: &str,
        plan: &str,
        step: PlanStep,
        access: &LimitedAccess,
    ) -> Result<Option<Self>> {
        let Some(request) = gate::latest_relevant(db, attempt, Some("plan"))? else {
            return Ok(None);
        };
        let phase = match step {
            PlanStep::Revision => "plan_review",
            PlanStep::Approval => "awaiting_plan_approval",
            PlanStep::Implementation => "awaiting_implementation_authorization",
        };
        let mut stmt = db.prepare(
            "SELECT snap.id,rr.id,s.id,g.id,g.config_revision,
               json_array(a.id,a.plan_hash,p.id,p.plan_json,p.profile_revision_id,a.configuration_hash,
                 a.selected_checks_revision,snap.id,m.id,r.id,r.handoff_hash,r.prompt_hash,c.id,
                 r.budget_spent_at,r.settings_revision,s.id,s.transcript_epoch,g.id,g.authority_generation,
                 s.capability_key,ap.profile_hash,ap.activation_id,rr.id,rr.outcome,rr.metadata_json,
                 (SELECT json_group_array(json_array(c.check_id,c.required,c.selected_by_generation_id)
                   ORDER BY c.check_id) FROM trip_selected_checks c
                   WHERE c.attempt_id=a.id AND c.revision=a.selected_checks_revision)),
               s.capability_identity_json
             FROM attempts a JOIN tasks t ON t.id=a.task_id
             JOIN trip_project_state ps ON ps.project_id=t.project_id
             JOIN trip_structured_plans p ON p.id=a.structured_plan_id AND p.attempt_id=a.id
               AND p.plan_hash=a.plan_hash AND p.profile_revision_id=ps.active_config_revision_id
               AND p.workflow_id=a.workflow_version
             JOIN workspaces w ON w.attempt_id=a.id
             JOIN claims c ON c.attempt_id=a.id AND c.task_id=t.id AND c.state='running'
               AND c.repository_identity=w.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
             JOIN snapshots snap ON snap.attempt_id=a.id AND snap.workspace_id=w.id
               AND snap.kind='plan' AND snap.complete=1 AND snap.manifest_hash=a.plan_hash
             JOIN role_results m ON m.id=json_extract(snap.manifest_json,'$.role_result_id')
               AND m.role_generation_id=snap.source_role_generation_id AND m.outcome='plan_ready'
               AND m.consumed_at IS NOT NULL AND json_extract(m.metadata_json,'$.structured_plan')=p.plan_json
             JOIN role_generations manager ON manager.id=m.role_generation_id
               AND manager.attempt_id=a.id AND manager.role='manager' AND manager.config_revision=snap.source_settings_revision
             JOIN review_requests r ON r.attempt_id=a.id AND r.id=?4 AND r.review_kind='plan'
               AND r.candidate_hash=a.plan_hash AND r.budget_spent_at IS NOT NULL
               AND r.ambiguity_state='none' AND r.replacement_of IS NULL
             JOIN role_generations g ON g.id=r.role_generation_id AND g.attempt_id=a.id
               AND g.role='plan_reviewer' AND g.config_revision=r.settings_revision AND g.status='exited'
             JOIN role_settings rs ON rs.task_id=t.id AND rs.role=g.role AND rs.effective_generation_id=g.id
               AND rs.revision=g.config_revision
             JOIN trip_attempt_profiles ap ON ap.attempt_id=a.id AND ap.role=g.role
               AND ap.settings_revision=g.config_revision AND ap.project_config_revision_id=p.profile_revision_id
             JOIN sessions s ON s.id=r.session_id AND s.role_generation_id=g.id AND s.provider=g.provider
               AND s.capability_key=ap.capability_key AND s.capability_identity_json IS NOT NULL AND s.status='exited'
               AND json_extract(s.exit_json,'$.process_group_quiescent')=1
             JOIN role_results rr ON rr.session_id=s.id AND rr.role_generation_id=g.id
               AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
               AND json_extract(rr.metadata_json,'$.review_kind')='plan'
               AND json_extract(rr.metadata_json,'$.candidate_hash')=a.plan_hash
             WHERE a.id=?1 AND a.plan_hash=?2 AND a.phase=?3 AND t.attention='none'
               AND a.id=(SELECT id FROM attempts WHERE task_id=t.id ORDER BY created_at DESC,rowid DESC LIMIT 1)
               AND p.implementation_authorized_at IS NULL AND a.plan_approved_at IS p.approved_at
               AND (p.approved_at IS NOT NULL)=(?3='awaiting_implementation_authorization')
               AND CASE WHEN ?3='plan_review' THEN r.delivery_state='delivered' AND r.verdict IS NULL
                 AND rr.outcome IN ('needs_rework','request_changes') AND rr.consumed_at IS NULL
               ELSE p.review_request_id=r.id AND p.reviewed_at IS NOT NULL AND r.verdict='approved'
                 AND NOT EXISTS(SELECT 1 FROM trip_unsettled_reviews WHERE attempt_id=a.id)
                 AND r.delivery_state='finished' AND rr.outcome='approved' AND rr.consumed_at IS NOT NULL END
               AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id IN (m.id,rr.id))
               AND NOT EXISTS(SELECT 1 FROM role_results other WHERE other.id!=rr.id
                 AND other.role_generation_id=g.id AND other.session_id=s.id
                 AND json_extract(other.metadata_json,'$.review_request_id')=r.id
                 AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=other.id))
               AND NOT EXISTS(SELECT 1 FROM trip_review_successions WHERE successor=r.id)
               AND NOT EXISTS(SELECT 1 FROM controls WHERE attempt_id=a.id
                 AND kind IN ('pause_after_role','manager_stop','manager_change')
                 AND state NOT IN ('finished','cancelled','superseded','rejected'))
               AND NOT EXISTS(SELECT 1 FROM trip_selected_checks c WHERE c.attempt_id=a.id
                 AND c.revision=a.selected_checks_revision AND c.required=1 AND NOT EXISTS(
                   SELECT 1 FROM json_each(p.plan_json,'$.verification_matrix') v WHERE v.value->>'check_id'=c.check_id))
               AND NOT EXISTS(SELECT 1 FROM json_each(p.plan_json,'$.verification_matrix') v WHERE NOT EXISTS(
                 SELECT 1 FROM trip_selected_checks c JOIN trip_verification_checks vc ON vc.id=c.check_id
                 WHERE c.attempt_id=a.id AND c.revision=a.selected_checks_revision AND c.required=1
                   AND vc.project_id=t.project_id AND vc.config_revision_id=p.profile_revision_id
                   AND vc.enabled=1 AND c.check_id=v.value->>'check_id'))"
        )?;
        let mut rows = stmt.query(params![attempt, plan, phase, request])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let session: String = row.get(2)?;
        let generation: String = row.get(3)?;
        let revision = row.get(4)?;
        let identity: String = row.get(6)?;
        let review = Self {
            access: access.binding().into(),
            snapshot: row.get(0)?,
            request,
            result: row.get(1)?,
            hash: json_hash(&row.get::<_, String>(5)?)?,
        };
        if rows.next()?.is_some()
            || crate::review::require_review_input(
                db,
                &review.request,
                &session,
                &generation,
                revision,
            )
            .is_err()
        {
            return Ok(None);
        }
        let Some(bound) =
            crate::trip::attempt_launch_identity(db, attempt, RoleKind::PlanReviewer, revision)?
        else {
            return Ok(None);
        };
        if serde_json::from_str::<Value>(&identity)? != serde_json::to_value(bound)? {
            return Ok(None);
        }
        Ok(Some(review))
    }

    // An interruption may separate the two commits. Only the same reviewed
    // revision and grant can spend the second decision.
    fn approved(&self, db: &Connection, attempt: &str, grant: &str) -> Result<bool> {
        Ok(db.query_row(
            "SELECT count(*)=1 FROM attempts a JOIN audit_events e ON e.entity_id=a.task_id AND e.entity_kind='task'
             WHERE a.id=?1 AND e.event_code='task_access.decision' AND e.actor_kind='service'
               AND e.created_at=a.plan_approved_at AND json_extract(e.detail_json,'$.state')='plan_approved'
               AND json_extract(e.detail_json,'$.grant_id')=?2 AND json_extract(e.detail_json,'$.attempt_id')=a.id
               AND json_extract(e.detail_json,'$.reviewed_trip.review_hash')=?3",
            params![attempt, grant, self.hash], |row| row.get(0),
        )?)
    }
}
