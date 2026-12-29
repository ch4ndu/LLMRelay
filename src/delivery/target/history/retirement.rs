use super::super::model::{hash, Source};
use super::super::{gate::inspection::repair, settlement::Turn};
use super::Closure;
use crate::{domain::HumanCommand, store::json_hash};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub(in crate::delivery::target) struct RetirementOrder {
    pub operation: String,
    pub version: i64,
    pub pin: String,
}

// A paid retirement has no verdict in Source. Keep its identity in the
// digested comparison, independent of later changes to the live review.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::delivery::target) struct Retirement {
    pub(super) request: String,
    pub(in crate::delivery::target) binding: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::delivery::target) turn: Option<Turn>,
}

impl Retirement {
    pub(super) fn valid(&self) -> bool {
        (1..=128).contains(&self.request.len())
            && hash(&self.binding)
            && self.turn.as_ref().is_none_or(|turn| {
                hash(&turn.physical)
                    && turn
                        .retirement
                        .as_ref()
                        .is_none_or(|pin| turn.recovered && !turn.coordinated && hash(pin))
            })
    }

    pub(super) fn matches_history(
        &self,
        db: &Connection,
        source: &Source,
        descendant: bool,
    ) -> Result<Option<Closure>> {
        let Some((current, origin)) = Self::recorded(db, source, &self.request, None)? else {
            return Ok(None);
        };
        if current.binding != self.binding {
            return Ok(None);
        }
        let matches = match (current.turn, &self.turn) {
            (None, None) => true,
            (Some(turn), Some(saved)) if descendant => turn.matches(db, &self.request, saved)?,
            (Some(mut turn), Some(saved)) => turn.bind(db, &self.request)? && &turn == saved,
            _ => false,
        };
        Ok(matches.then_some(origin))
    }

    pub(in crate::delivery::target) fn authenticate(
        db: &Connection,
        source: &Source,
        request: String,
    ) -> Result<Option<Self>> {
        let Some((mut retirement, _)) = Self::recorded(db, source, &request, None)? else {
            return Ok(None);
        };
        if let Some(turn) = &mut retirement.turn {
            if !turn.bind(db, &request)? {
                return Ok(None);
            }
        }
        Ok(Some(retirement))
    }

    pub(in crate::delivery::target) fn recorded(
        db: &Connection,
        source: &Source,
        request: &str,
        repeat: Option<(&str, i64)>,
    ) -> Result<Option<(Self, Closure)>> {
        // A later repair can advance the attempt's counter after an ordinary
        // review was retired. Keep the round that the decision actually saw.
        let receipt = db.query_row(
            "SELECT json_array(d.operation_id,d.created_at,r.id,r.budget_spent_at,r.prompt_hash,r.handoff_hash,
                r.review_scope_hash,f.operation_id,coalesce(f.cycle,later.cycle-1,a.final_repair_round),f.request_hash,
                f.authorized_task_version,f.reviewer_profile_hash),d.operation_id,
                EXISTS(SELECT 1 FROM recovery_records h WHERE h.session_id=r.session_id
                  AND h.attempt_id=r.attempt_id AND h.created_at BETWEEN r.budget_spent_at AND r.updated_at)
                OR EXISTS(SELECT 1 FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
                  WHERE m.request_id=r.id AND i.state='delivery_unknown')
                OR EXISTS(SELECT 1 FROM sessions s WHERE s.id=r.session_id
                  AND json_extract(s.invocation_input_json,'$.review_request_id')=r.id
                  AND json_extract(s.exit_json,'$.source')='recorded_process_inventory_reconciled')
             FROM review_requests r JOIN attempts a ON a.id=r.attempt_id AND a.task_id=?1
             JOIN trip_progression_decisions d
               ON d.task_id=a.task_id AND d.attempt_id=r.attempt_id AND d.action='retire'
               AND json_extract(d.detail_json,'$.effect.outcome')='review_retired'
               AND json_extract(d.detail_json,'$.candidate.freeze_id')=?2
               AND json_extract(d.detail_json,'$.candidate.snapshot_id')=?3
               AND json_extract(d.detail_json,'$.candidate.manifest_hash')=r.candidate_hash
               AND json_extract(d.detail_json,'$.latest_review.id')=r.id
               AND json_extract(d.detail_json,'$.latest_review.kind')=r.review_kind
               AND json_extract(d.detail_json,'$.latest_review.candidate_hash')=r.candidate_hash
               AND json_extract(d.detail_json,'$.latest_review.session_id')=r.session_id
               AND json_extract(d.detail_json,'$.latest_review.generation_id')=r.role_generation_id
               AND json_extract(d.detail_json,'$.latest_review.settings_revision')=r.settings_revision
               AND json_extract(d.detail_json,'$.latest_review.delivery_state')='delivered'
               AND json_extract(d.detail_json,'$.latest_review.verdict') IS NULL
               AND json_extract(d.detail_json,'$.latest_review.result_id') IS NULL
             LEFT JOIN trip_repair_cycles f ON f.attempt_id=a.id AND f.review_request_id=r.id
             LEFT JOIN trip_repair_cycles later ON f.operation_id IS NULL AND later.attempt_id=a.id
               AND later.operation_id=(SELECT next.operation_id FROM trip_repair_cycles next
                 WHERE next.attempt_id=a.id AND next.created_at>d.created_at
                   AND next.authorized_task_version>json_extract(d.detail_json,'$.decision.expected_version')
                 ORDER BY next.cycle LIMIT 1)
             WHERE r.id=?4 AND r.attempt_id=?5 AND r.ambiguity_state='none'
               AND r.delivery_state='abandoned' AND r.verdict IS NULL AND r.budget_spent_at IS NOT NULL
               AND r.candidate_hash=?6 AND d.gate='acceptance' AND (
               (f.review_request_id IS NULL AND (r.review_kind!='code' OR coalesce(later.cycle-1,a.final_repair_round)=0)
                 AND NOT EXISTS(SELECT 1 FROM trip_review_resumes WHERE request_id=r.id AND dedicated))
               OR (r.review_kind='code' AND f.task_id=d.task_id
                 AND f.state='closed' AND f.closed_reason='reviewer_exited_without_result'
                 AND f.spent_at=r.budget_spent_at AND f.verdict IS NULL
                 AND f.candidate_snapshot_id=?3 AND f.candidate_hash=r.candidate_hash
                 AND f.reviewer_session_id=r.session_id AND f.reviewer_generation_id=r.role_generation_id
                 AND f.reviewer_settings_revision=r.settings_revision
                 AND f.plan_hash=a.plan_hash AND f.configuration_hash IS a.configuration_hash
                 AND a.final_repair_round>0
                 AND (json_type(f.detail_json,'$.cycle') IS NULL
                   OR f.cycle=json_extract(f.detail_json,'$.cycle'))))
             GROUP BY r.id HAVING count(*)=1",
            params![source.task_id, source.round_id, source.snapshot_id, request, source.attempt_id, source.candidate_hash],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)),
        ).optional()?;
        // Preserve the original manual digest. Interrupted recordings additionally
        // need the recovery command and the exact paid turn it settled.
        let manual = match &receipt {
            Some((receipt, _, false)) => {
                return Ok(Some((
                    Self {
                        request: request.into(),
                        binding: json_hash(receipt)?,
                        turn: None,
                    },
                    Closure::Manual,
                )));
            }
            Some((receipt, operation, true)) => {
                let Some(order) = retirement_order(db, operation, receipt)? else {
                    return Ok(None);
                };
                Some(order)
            }
            None => None,
        };
        let Some((turn, binding)) = repair::closed(db, source, request, repeat, manual.as_ref())?
        else {
            return Ok(None);
        };
        let origin = if manual.is_some() {
            Closure::Manual
        } else if turn.coordinated {
            Closure::Coordinator
        } else {
            Closure::Ambiguous
        };
        Ok(Some((
            Self {
                request: request.into(),
                binding,
                turn: Some(turn),
            },
            origin,
        )))
    }
}

fn retirement_order(
    db: &Connection,
    operation: &str,
    receipt: &str,
) -> Result<Option<RetirementOrder>> {
    let row = db.query_row(
        "SELECT json_extract(d.detail_json,'$.decision'),o.request_hash,e.new_version-1,e.id
         FROM trip_progression_decisions d JOIN tasks t ON t.id=d.task_id
         JOIN review_requests r ON r.id=json_extract(d.detail_json,'$.latest_review.id')
           AND r.attempt_id=d.attempt_id AND r.updated_at=d.created_at
         JOIN audit_events e ON e.operation_id=d.operation_id AND e.actor_kind='human'
           AND e.event_code='human.command.applied' AND e.entity_kind='task' AND e.entity_id=d.task_id
           AND e.created_at=d.created_at AND e.new_version BETWEEN 2 AND t.version
         JOIN operation_receipts o ON o.operation_id=e.operation_id AND o.actor_key='human_control'
           AND o.operation_kind='human_command' AND o.result_json=e.detail_json AND o.created_at=e.created_at
           AND json_extract(o.result_json,'$.detail')=d.detail_json
           AND json_extract(o.result_json,'$.operation_id')=d.operation_id
           AND json_extract(o.result_json,'$.entity_kind')='task'
           AND json_extract(o.result_json,'$.entity_id')=d.task_id
           AND json_extract(o.result_json,'$.state')='review_retired'
           AND json_extract(o.result_json,'$.version')=e.new_version
         WHERE d.operation_id=?1 AND d.gate='acceptance'
           AND json_extract(d.detail_json,'$.actor')='human_control'
           AND json_extract(d.detail_json,'$.decision.kind')='progression'
           AND json_extract(d.detail_json,'$.decision.action')=d.action
           AND json_extract(d.detail_json,'$.decision.gate')=d.gate
           AND json_extract(d.detail_json,'$.decision.task_id')=d.task_id
           AND json_extract(d.detail_json,'$.decision.attempt_id')=d.attempt_id
           AND json_extract(d.detail_json,'$.decision.operation_id')=d.operation_id
           AND json_extract(d.detail_json,'$.decision.expected_version')=e.new_version-1
         GROUP BY d.operation_id HAVING count(*)=1",
        [operation], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get::<_, String>(3)?)),
    ).optional()?;
    let Some((raw, hash, version, event)) = row else {
        return Ok(None);
    };
    if json_hash(&serde_json::from_str::<HumanCommand>(&raw)?)? != hash {
        return Ok(None);
    }
    Ok(Some(RetirementOrder {
        operation: operation.into(),
        version,
        pin: json_hash(&(receipt, event, hash))?,
    }))
}
