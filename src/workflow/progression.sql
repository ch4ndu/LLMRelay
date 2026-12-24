CREATE TABLE IF NOT EXISTS trip_progression_decisions (
    operation_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    action TEXT NOT NULL,
    gate TEXT NOT NULL,
    detail_json TEXT NOT NULL CHECK(json_valid(detail_json)),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS progression_task ON trip_progression_decisions(task_id);
CREATE TABLE IF NOT EXISTS trip_review_limits (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    delivery_cap INTEGER CHECK(delivery_cap > 0),
    extra_repairs INTEGER NOT NULL DEFAULT 0 CHECK(extra_repairs >= 0)
);
CREATE TABLE IF NOT EXISTS trip_repair_history AS
    SELECT 0 AS cycle, f.* FROM final_repair_rechecks f WHERE 0;
-- A failed delivery and its explicitly authorized replacement share a cycle.
CREATE UNIQUE INDEX IF NOT EXISTS repair_cycle ON trip_repair_history(attempt_id,cycle,
    COALESCE(CASE WHEN json_valid(detail_json) THEN json_extract(detail_json,'$.replacement_of') END,''));
CREATE UNIQUE INDEX IF NOT EXISTS repair_request ON trip_repair_history(review_request_id);
CREATE UNIQUE INDEX IF NOT EXISTS repair_operation ON trip_repair_history(operation_id);
CREATE VIEW IF NOT EXISTS trip_repair_cycles AS
    SELECT a.final_repair_round AS cycle,f.* FROM final_repair_rechecks f
    JOIN attempts a ON a.id=f.attempt_id
    UNION ALL SELECT * FROM trip_repair_history;
CREATE VIEW IF NOT EXISTS trip_counted_repairs AS
    SELECT f.* FROM trip_repair_cycles f
    WHERE NOT EXISTS(SELECT 1 FROM review_requests r
        JOIN trip_repair_cycles successor ON successor.review_request_id=r.id
        WHERE r.replacement_of=f.review_request_id);
-- The invocation receipt owns delivery state. Only the first invocation of
-- a dedicated recheck spends the request itself instead of an extra call.
CREATE TABLE IF NOT EXISTS trip_review_resumes (
    invocation_id TEXT PRIMARY KEY REFERENCES resume_invocations(id),
    request_id TEXT NOT NULL REFERENCES review_requests(id),
    dedicated INTEGER NOT NULL CHECK(dedicated IN (0,1))
);
CREATE INDEX IF NOT EXISTS trip_resume_request ON trip_review_resumes(request_id);
CREATE TABLE IF NOT EXISTS trip_recheck_lineage (
    operation_id TEXT PRIMARY KEY,
    native_session_id TEXT,
    prior_epoch TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS trip_repair_started AFTER INSERT ON final_repair_rechecks
WHEN NEW.state='authorized'
BEGIN
    INSERT INTO trip_recheck_lineage(operation_id,native_session_id,prior_epoch)
        SELECT NEW.operation_id,native_session_id,transcript_epoch FROM sessions
        WHERE id=NEW.reviewer_session_id AND role_generation_id=NEW.reviewer_generation_id;
    UPDATE attempts SET manager_conformance_revision=manager_conformance_revision+1
        WHERE id=NEW.attempt_id;
END;

DROP TRIGGER IF EXISTS trip_review_retry_limit;
DROP VIEW IF EXISTS trip_review_usage;
CREATE VIEW trip_review_usage AS
    SELECT task_id,SUM(spent) AS spent,SUM(reserved) AS reserved FROM (
        SELECT a.task_id,r.budget_spent_at IS NOT NULL AS spent,
            r.id IS NOT NULL AND r.budget_spent_at IS NULL AND r.delivery_state IN
                ('reserved','launching','ambiguous','delivered') AS reserved
        FROM attempts a LEFT JOIN review_requests r ON r.attempt_id=a.id
        UNION ALL
        SELECT a.task_id,i.state IN ('running','exited','delivery_unknown'),
               i.state IN ('reserved','spawning')
        FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
        JOIN review_requests r ON r.id=m.request_id JOIN attempts a ON a.id=r.attempt_id
        WHERE m.dedicated=0
    ) GROUP BY task_id;
CREATE TRIGGER trip_review_retry_limit BEFORE UPDATE OF delivery_state ON review_requests
WHEN NEW.delivery_state IN ('launching','reserved') AND OLD.delivery_state='nondelivered'
 AND (EXISTS(SELECT 1 FROM attempts a JOIN trip_review_limits l ON l.task_id=a.task_id
     JOIN trip_review_usage u ON u.task_id=a.task_id WHERE a.id=NEW.attempt_id
     AND u.spent+u.reserved>=l.delivery_cap)
 OR (NOT EXISTS(SELECT 1 FROM final_repair_rechecks WHERE review_request_id=NEW.id)
     AND NOT EXISTS(SELECT 1 FROM review_budgets WHERE attempt_id=NEW.attempt_id
         AND review_kind=NEW.review_kind AND spent<initial_allowance+extension_allowance)))
BEGIN SELECT RAISE(ABORT,'Increase the review allowance or task limit before retrying.'); END;

-- Running may later become unknown or exited. Only the first transition
-- out of reservation spends capacity, including during startup recovery.
CREATE TRIGGER IF NOT EXISTS trip_review_resume_delivery AFTER UPDATE OF state ON resume_invocations
WHEN OLD.state IN ('reserved','spawning') AND NEW.state IN
    ('running','delivery_unknown','exited','proven_nondelivery','proven_nondelivery_cleanup_unknown')
 AND EXISTS(SELECT 1 FROM trip_review_resumes WHERE invocation_id=NEW.id)
BEGIN
    UPDATE review_budgets SET spent=spent+1
        WHERE NEW.state IN ('running','delivery_unknown','exited')
          AND (attempt_id,review_kind) IN (SELECT r.attempt_id,r.review_kind
              FROM trip_review_resumes m JOIN review_requests r ON r.id=m.request_id
              WHERE m.invocation_id=NEW.id AND m.dedicated=0);
    UPDATE review_requests SET delivery_state=CASE NEW.state
            WHEN 'delivery_unknown' THEN 'ambiguous'
            WHEN 'running' THEN 'delivered' WHEN 'exited' THEN 'delivered'
            ELSE 'nondelivered' END,
        ambiguity_state=CASE WHEN NEW.state='delivery_unknown' THEN 'delivery_unknown'
            WHEN NEW.state LIKE 'proven_nondelivery%' THEN 'proven_nondelivery' ELSE 'none' END,
        budget_spent_at=CASE WHEN NEW.state IN ('running','delivery_unknown','exited') THEN NEW.updated_at END,
        updated_at=NEW.updated_at
        WHERE id=(SELECT request_id FROM trip_review_resumes WHERE invocation_id=NEW.id AND dedicated=1)
          AND delivery_state='launching';
    UPDATE final_repair_rechecks SET state='spent',spent_at=NEW.updated_at,updated_at=NEW.updated_at
        WHERE review_request_id=(SELECT request_id FROM trip_review_resumes WHERE invocation_id=NEW.id AND dedicated=1)
          AND state='reserved' AND NEW.state IN ('running','delivery_unknown','exited');
END;

CREATE TRIGGER IF NOT EXISTS progression_decision_update BEFORE UPDATE ON trip_progression_decisions
BEGIN SELECT RAISE(ABORT,'Human decisions are immutable'); END;
CREATE TRIGGER IF NOT EXISTS progression_decision_delete BEFORE DELETE ON trip_progression_decisions
BEGIN SELECT RAISE(ABORT,'Human decisions are immutable'); END;
CREATE TRIGGER IF NOT EXISTS repair_history_update BEFORE UPDATE ON trip_repair_history
BEGIN SELECT RAISE(ABORT,'Repair history is immutable'); END;
CREATE TRIGGER IF NOT EXISTS repair_history_delete BEFORE DELETE ON trip_repair_history
BEGIN SELECT RAISE(ABORT,'Repair history is immutable'); END;
-- Recovery owns the task version while the incident is open. A standalone
-- abandonment must also invalidate the previous human decision.
DROP TRIGGER IF EXISTS repair_abandoned;
CREATE TRIGGER repair_abandoned AFTER UPDATE OF delivery_state ON review_requests
WHEN NEW.delivery_state='abandoned' AND OLD.delivery_state='ambiguous'
 AND NEW.budget_spent_at IS NOT NULL AND NEW.verdict IS NULL
 AND EXISTS(SELECT 1 FROM final_repair_rechecks WHERE attempt_id=NEW.attempt_id
            AND review_request_id=NEW.id AND state='spent')
BEGIN
    UPDATE final_repair_rechecks SET state='closed',closed_reason='ambiguous_delivery_resolved',
        updated_at=NEW.updated_at WHERE review_request_id=NEW.id AND state='spent';
    UPDATE attempts SET phase='needs_input',updated_at=NEW.updated_at WHERE id=NEW.attempt_id;
    UPDATE tasks SET attention='needs_input',version=version+1,updated_at=NEW.updated_at
        WHERE id=(SELECT task_id FROM attempts WHERE id=NEW.attempt_id)
          AND attention NOT IN ('paused','pause_requested','needs_recovery','restart_parked')
          AND NEW.ambiguity_state IS NOT 'human_abandoned_after_verified_quiescence';
    UPDATE controls SET state='superseded',updated_at=NEW.updated_at
        WHERE attempt_id=NEW.attempt_id AND kind='transition_proposal' AND state='proposed';
    INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
        SELECT lower(hex(randomblob(16))),f.operation_id,'service','attempt.final_repair_recheck.closed',
               'attempt',NEW.attempt_id,json_object('closed_reason',f.closed_reason,
               'review_request_id',NEW.id,'spent_at',NEW.budget_spent_at,'cycle',a.final_repair_round),
               NEW.updated_at
        FROM final_repair_rechecks f JOIN attempts a ON a.id=f.attempt_id WHERE f.review_request_id=NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS state_revision_trip_progression_decisions_insert AFTER INSERT ON trip_progression_decisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;
DROP TRIGGER IF EXISTS state_revision_trip_progression_decisions_update;
CREATE TRIGGER state_revision_trip_progression_decisions_update AFTER UPDATE ON trip_progression_decisions
WHEN OLD.operation_id IS NOT NEW.operation_id OR OLD.task_id IS NOT NEW.task_id
  OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.action IS NOT NEW.action
  OR OLD.gate IS NOT NEW.gate OR OLD.detail_json IS NOT NEW.detail_json
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_trip_progression_decisions_delete AFTER DELETE ON trip_progression_decisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER IF NOT EXISTS state_revision_trip_review_limits_insert AFTER INSERT ON trip_review_limits
BEGIN UPDATE state_revision SET revision = revision + 1; END;
DROP TRIGGER IF EXISTS state_revision_trip_review_limits_update;
CREATE TRIGGER state_revision_trip_review_limits_update AFTER UPDATE ON trip_review_limits
WHEN OLD.task_id IS NOT NEW.task_id OR OLD.delivery_cap IS NOT NEW.delivery_cap
  OR OLD.extra_repairs IS NOT NEW.extra_repairs
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_trip_review_limits_delete AFTER DELETE ON trip_review_limits
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER IF NOT EXISTS state_revision_trip_repair_history_insert AFTER INSERT ON trip_repair_history
BEGIN UPDATE state_revision SET revision = revision + 1; END;
DROP TRIGGER IF EXISTS state_revision_trip_repair_history_update;
CREATE TRIGGER state_revision_trip_repair_history_update AFTER UPDATE ON trip_repair_history
WHEN OLD.cycle IS NOT NEW.cycle OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.task_id IS NOT NEW.task_id OR OLD.provenance_kind IS NOT NEW.provenance_kind
  OR OLD.operation_id IS NOT NEW.operation_id OR OLD.request_hash IS NOT NEW.request_hash
  OR OLD.authorized_task_version IS NOT NEW.authorized_task_version
  OR OLD.plan_hash IS NOT NEW.plan_hash OR OLD.configuration_hash IS NOT NEW.configuration_hash
  OR OLD.approved_code_request_id IS NOT NEW.approved_code_request_id
  OR OLD.prior_candidate_hash IS NOT NEW.prior_candidate_hash
  OR OLD.final_request_id IS NOT NEW.final_request_id OR OLD.final_result_id IS NOT NEW.final_result_id
  OR OLD.rejected_code_request_id IS NOT NEW.rejected_code_request_id
  OR OLD.rejected_code_result_id IS NOT NEW.rejected_code_result_id
  OR OLD.reviewer_generation_id IS NOT NEW.reviewer_generation_id
  OR OLD.reviewer_session_id IS NOT NEW.reviewer_session_id
  OR OLD.reviewer_settings_revision IS NOT NEW.reviewer_settings_revision
  OR OLD.reviewer_profile_hash IS NOT NEW.reviewer_profile_hash
  OR OLD.detail_json IS NOT NEW.detail_json OR OLD.state IS NOT NEW.state
  OR OLD.candidate_hash IS NOT NEW.candidate_hash
  OR OLD.candidate_snapshot_id IS NOT NEW.candidate_snapshot_id
  OR OLD.review_request_id IS NOT NEW.review_request_id OR OLD.spent_at IS NOT NEW.spent_at
  OR OLD.verdict IS NOT NEW.verdict OR OLD.closed_reason IS NOT NEW.closed_reason
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_trip_repair_history_delete AFTER DELETE ON trip_repair_history
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER IF NOT EXISTS state_revision_trip_review_resumes_insert AFTER INSERT ON trip_review_resumes
BEGIN UPDATE state_revision SET revision = revision + 1; END;
DROP TRIGGER IF EXISTS state_revision_trip_review_resumes_update;
CREATE TRIGGER state_revision_trip_review_resumes_update AFTER UPDATE ON trip_review_resumes
WHEN OLD.invocation_id IS NOT NEW.invocation_id OR OLD.request_id IS NOT NEW.request_id
  OR OLD.dedicated IS NOT NEW.dedicated
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_trip_review_resumes_delete AFTER DELETE ON trip_review_resumes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER IF NOT EXISTS state_revision_trip_recheck_lineage_insert AFTER INSERT ON trip_recheck_lineage
BEGIN UPDATE state_revision SET revision = revision + 1; END;
DROP TRIGGER IF EXISTS state_revision_trip_recheck_lineage_update;
CREATE TRIGGER state_revision_trip_recheck_lineage_update AFTER UPDATE ON trip_recheck_lineage
WHEN OLD.operation_id IS NOT NEW.operation_id OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.prior_epoch IS NOT NEW.prior_epoch
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_trip_recheck_lineage_delete AFTER DELETE ON trip_recheck_lineage
BEGIN UPDATE state_revision SET revision = revision + 1; END;
