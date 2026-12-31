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
-- terms.sql installs the real view after its tables exist.
CREATE VIEW IF NOT EXISTS locally_accepted_results AS
    SELECT NULL AS operation_id,NULL AS task_id,NULL AS attempt_id WHERE 0;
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
-- A dedicated resume is the delivery of its request. Other resumes are
-- additional calls. The budget counter is a floor for ordinary allowance
-- consumption, never a second source of task-wide delivery charges.
DROP VIEW IF EXISTS trip_review_calls;
DROP VIEW IF EXISTS trip_request_charges;
CREATE VIEW trip_request_charges AS
    SELECT r.*,r.rowid AS ordinal,
        (r.budget_spent_at IS NOT NULL OR
          (r.delivery_state='finished' AND r.ambiguity_state='none'
           AND COALESCE(r.verdict IN ('approved','request_changes','needs_rework'),0))) AS charged
    FROM review_requests r;

CREATE VIEW trip_review_calls AS
    SELECT r.attempt_id,r.review_kind,r.charged AS spent,
        NOT r.charged AND (r.delivery_state IN ('reserved','launching','delivered','ambiguous')
            OR r.ambiguity_state!='proven_nondelivery') AS reserved,
        NOT EXISTS(SELECT 1 FROM trip_repair_cycles f WHERE f.review_request_id=r.id) AS ordinary
    FROM trip_request_charges r
    UNION ALL
    SELECT r.attempt_id,r.review_kind,i.state IN ('running','exited','delivery_unknown'),
           i.state IN ('reserved','spawning'),1
    FROM trip_review_resumes m JOIN resume_invocations i ON i.id=m.invocation_id
    JOIN review_requests r ON r.id=m.request_id WHERE m.dedicated=0;

DROP VIEW IF EXISTS trip_unsettled_reviews;
-- Settlement needs a successor. Repair history additionally checks that it
-- is the next paid delivery and authenticates the operation that ordered it.
DROP VIEW IF EXISTS trip_review_successions;
CREATE VIEW trip_review_successions AS
    SELECT r.id AS predecessor,n.id AS successor,i.id AS authority
    FROM review_requests r JOIN switch_intents i ON i.old_generation_id=r.role_generation_id
    JOIN role_generations g ON g.id=i.old_generation_id
    JOIN sessions s ON s.role_generation_id=g.id AND s.id=r.session_id
    JOIN review_requests n ON n.role_generation_id=i.new_generation_id
    WHERE i.attempt_id=r.attempt_id AND i.state IN ('dispatched','completed') AND g.status='replaced'
      AND g.attempt_id=r.attempt_id AND g.role=i.role
      AND s.status='exited' AND json_extract(s.exit_json,'$.process_group_quiescent')=1
      AND n.attempt_id=r.attempt_id AND n.review_kind=r.review_kind
      AND n.candidate_hash=r.candidate_hash AND n.rowid>r.rowid
      AND (r.delivery_state='finished'
           OR (r.delivery_state='replaced' AND r.ambiguity_state='interrupted_replacement'))
    UNION ALL
    SELECT r.id,n.id,e.id FROM review_requests r
    JOIN audit_events e ON e.entity_kind='session' AND e.entity_id=r.session_id
    JOIN audit_events rejected ON rejected.id=json_extract(e.detail_json,'$.rejection_event_id')
    JOIN review_requests n ON n.attempt_id=r.attempt_id AND n.review_kind=r.review_kind
      AND n.candidate_hash=r.candidate_hash AND n.rowid>r.rowid AND n.role_generation_id!=r.role_generation_id
    WHERE r.delivery_state='superseded_after_rejected_resume'
      AND e.event_code='session.resume.fresh_route.reserved' AND e.actor_kind='human'
      AND rejected.event_code='session.resume.rejected' AND rejected.actor_kind='service'
      AND rejected.entity_kind='session' AND rejected.entity_id=r.session_id
      AND json_extract(rejected.detail_json,'$.review_request_id')=r.id
      AND json_extract(rejected.detail_json,'$.role_generation_id')=r.role_generation_id
      AND json_extract(rejected.detail_json,'$.attempt_id')=r.attempt_id
      AND json_extract(rejected.detail_json,'$.transcript_epoch')=json_extract(e.detail_json,'$.transcript_epoch')
      AND json_extract(rejected.detail_json,'$.resume_count')=json_extract(e.detail_json,'$.resume_count')
      AND json_extract(e.detail_json,'$.fresh_dispatch')='coordinator'
      AND json_extract(e.detail_json,'$.attempt_id')=r.attempt_id
      AND json_extract(e.detail_json,'$.role_generation_id')=r.role_generation_id;
CREATE VIEW trip_unsettled_reviews AS
    SELECT r.attempt_id FROM trip_request_charges r WHERE NOT COALESCE(
        (r.delivery_state='finished' AND r.verdict IN ('approved','request_changes','needs_rework') AND r.charged)
        OR (r.delivery_state IN ('abandoned','nondelivered','failed')
            AND (r.charged OR r.ambiguity_state='proven_nondelivery'))
        OR (r.charged AND r.delivery_state IN ('replaced','superseded_after_rejected_resume')
            AND EXISTS(SELECT 1 FROM trip_review_successions WHERE predecessor=r.id)),0)
    UNION ALL
    SELECT attempt_id FROM switch_intents
    WHERE state NOT IN ('dispatched','completed','cancelled','superseded');

-- A legacy approval cannot establish whether an increment is still pending.
-- Keep it distinct from both a new approval and a versioned issuance.
DROP VIEW IF EXISTS trip_final_recheck_receipts;
CREATE VIEW trip_final_recheck_receipts AS
    WITH approvals AS (
        SELECT f.attempt_id,f.cycle,f.operation_id,f.review_request_id,f.candidate_hash,c.rowid AS ordinal,
            (a.final_repair_round=f.cycle AND a.candidate_hash=f.candidate_hash
             AND a.plan_hash=f.plan_hash AND a.configuration_hash IS f.configuration_hash
             AND EXISTS(SELECT 1 FROM snapshots s WHERE s.id=f.candidate_snapshot_id
                AND s.attempt_id=f.attempt_id AND s.kind='candidate' AND s.complete=1
                AND s.manifest_hash=f.candidate_hash)
             AND EXISTS(SELECT 1 FROM final_repair_rechecks live WHERE live.attempt_id=f.attempt_id
                AND live.review_request_id=f.review_request_id)) AS current_recheck,
            COALESCE(p.operation_id=f.operation_id AND p.entity_kind='attempt' AND p.entity_id=f.attempt_id
             AND p.actor_kind='service' AND p.event_code='attempt.final_recheck.approved'
             AND p.detail_json=json_object('cycle',f.cycle,'request_id',f.review_request_id,
                 'candidate_hash',f.candidate_hash)
             AND f.task_id=a.task_id AND f.spent_at IS NOT NULL AND c.budget_spent_at IS NOT NULL
             AND c.attempt_id=f.attempt_id AND c.review_kind='code' AND c.candidate_hash=f.candidate_hash
             AND c.delivery_state='finished' AND c.verdict='approved'
             AND c.role_generation_id=f.reviewer_generation_id AND c.session_id=f.reviewer_session_id
             AND c.settings_revision=f.reviewer_settings_revision,0) AS approved
        FROM trip_repair_cycles f JOIN attempts a ON a.id=f.attempt_id
        LEFT JOIN review_requests c ON c.id=f.review_request_id
        LEFT JOIN audit_events p ON p.id='final-recheck:'||f.review_request_id
        WHERE f.state='approved' AND f.verdict='approved'
    )
    SELECT f.*,f.approved AND e.id IS NULL AS pending,
        COALESCE(f.approved AND e.operation_id=f.operation_id AND e.entity_kind='attempt'
         AND e.entity_id=f.attempt_id AND e.actor_kind='service' AND e.event_code='attempt.phase.changed'
         AND CASE WHEN json_valid(e.detail_json) THEN
             json_type(e.detail_json,'$.budget_version')='integer'
             AND json_extract(e.detail_json,'$.budget_version') BETWEEN 2 AND b.version
             AND e.detail_json=json_object('phase','final_review','cycle',f.cycle,
                'request_id',f.review_request_id,'candidate_hash',f.candidate_hash,
                'budget_id',b.id,'budget_version',json_extract(e.detail_json,'$.budget_version'),'increment',1)
         END,0) AS issued,
        EXISTS(SELECT 1 FROM trip_request_charges r WHERE r.attempt_id=f.attempt_id
            AND r.review_kind='final' AND r.ordinal>f.ordinal AND r.candidate_hash=f.candidate_hash
            AND (r.charged OR r.delivery_state IN ('reserved','launching','delivered','ambiguous')
                 OR r.ambiguity_state!='proven_nondelivery')
            AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles later JOIN review_requests c
                ON c.id=later.review_request_id WHERE later.attempt_id=f.attempt_id
                AND c.rowid>f.ordinal AND c.rowid<r.ordinal)) AS used
    FROM approvals f LEFT JOIN audit_events e ON e.id='final-followup:'||f.review_request_id
    LEFT JOIN review_budgets b ON b.attempt_id=f.attempt_id AND b.review_kind='final';

DROP VIEW IF EXISTS trip_final_followups;
CREATE VIEW trip_final_followups AS
    SELECT attempt_id,candidate_hash,used FROM trip_final_recheck_receipts WHERE issued;

DROP VIEW IF EXISTS trip_review_balances;
CREATE VIEW trip_review_balances AS
    WITH totals AS (
        SELECT b.*,MAX(b.spent,COALESCE(SUM(c.spent),0))+COALESCE(SUM(c.reserved),0) AS committed
        FROM review_budgets b LEFT JOIN trip_review_calls c
          ON c.attempt_id=b.attempt_id AND c.review_kind=b.review_kind AND c.ordinary
        GROUP BY b.attempt_id,b.review_kind
    ), ordinary AS (
        SELECT b.*,MAX(0,b.committed-MIN(b.extension_allowance,COALESCE(f.used,0))) AS ordinary_used,
            MAX(0,b.extension_allowance-COALESCE(f.issued,0)-
                CASE WHEN f.legacy THEN COALESCE((SELECT CASE WHEN json_valid(e.detail_json) THEN
                    CASE WHEN json_type(e.detail_json,'$.withheld')='integer'
                        AND json_extract(e.detail_json,'$.withheld')>=0
                        THEN json_extract(e.detail_json,'$.withheld') END END FROM audit_events e
                    WHERE e.id='final-legacy:'||b.id AND e.entity_kind='attempt' AND e.entity_id=b.attempt_id
                      AND e.actor_kind='service' AND e.event_code='attempt.final_legacy.withheld'),
                    b.extension_allowance) ELSE 0 END) AS transferable,
            (b.committed<b.initial_allowance+b.extension_allowance AND b.extension_allowance>=f.issued
                AND COALESCE(f.available,0)) AS followup
        FROM totals b LEFT JOIN (
            SELECT attempt_id,SUM(issued) AS issued,SUM(issued AND used) AS used,
                MAX(issued AND current_recheck AND NOT used) AS available,
                MAX(NOT pending AND NOT issued) AS legacy
            FROM trip_final_recheck_receipts GROUP BY attempt_id
        ) f ON f.attempt_id=b.attempt_id AND b.review_kind='final'
    )
    SELECT b.*,MAX(0,initial_allowance-ordinary_used) AS initial_left,
        MAX(0,transferable-MAX(0,ordinary_used-initial_allowance)) AS extension_left
    FROM ordinary b;

-- Only the immediate predecessor holds the cumulative snapshot.
CREATE VIEW trip_review_usage AS
    SELECT task_id,SUM(spent) AS spent,SUM(reserved) AS reserved FROM (
        SELECT a.task_id,COALESCE(c.spent,0) AS spent,COALESCE(c.reserved,0) AS reserved
        FROM attempts a LEFT JOIN trip_review_calls c ON c.attempt_id=a.id
        UNION ALL
        SELECT successor_task_id,spent,reserved FROM target_links WHERE disposition!='retired'
    ) GROUP BY task_id;

CREATE TRIGGER trip_review_retry_limit BEFORE UPDATE OF delivery_state ON review_requests
WHEN NEW.delivery_state IN ('launching','reserved') AND OLD.delivery_state='nondelivered'
 AND (EXISTS(SELECT 1 FROM attempts a JOIN trip_review_limits l ON l.task_id=a.task_id
     JOIN trip_review_usage u ON u.task_id=a.task_id WHERE a.id=NEW.attempt_id
     AND u.spent+u.reserved>=l.delivery_cap)
 OR OLD.budget_spent_at IS NOT NULL OR OLD.ambiguity_state!='proven_nondelivery'
 OR EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=NEW.id
           AND (state!='reserved' OR spent_at IS NOT NULL))
 OR (NOT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=NEW.id)
     AND NOT EXISTS(SELECT 1 FROM trip_review_balances WHERE attempt_id=NEW.attempt_id
         AND review_kind=NEW.review_kind AND (initial_left+extension_left>0 OR (followup
           AND NEW.candidate_hash=(SELECT candidate_hash FROM attempts WHERE id=NEW.attempt_id))))))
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

-- The coordinator releases an unlaunched reservation as nondelivered. A
-- separate Retire decision closes it as abandoned. Neither is a paid review.
DROP VIEW IF EXISTS target_source_heads;
DROP VIEW IF EXISTS target_latest_requests;
DROP VIEW IF EXISTS target_relevant_requests;
CREATE VIEW target_relevant_requests AS
SELECT r.* FROM review_requests r
WHERE NOT (r.id IS NOT NULL AND r.review_kind IN ('plan','code','final')
    AND r.delivery_state IN ('nondelivered','abandoned')
    AND r.ambiguity_state='proven_nondelivery' AND r.budget_spent_at IS NULL
    AND r.verdict IS NULL AND r.replacement_of IS NULL AND r.resume_count=0
    AND r.session_id IS NULL AND r.role_generation_id IS NULL AND r.settings_revision IS NULL
    AND EXISTS(SELECT 1 FROM attempts a WHERE a.id=r.attempt_id AND CASE
        WHEN r.handoff_json IS NOT NULL AND NOT json_valid(r.handoff_json) THEN 0
        -- Plan reservations store the plan hash in candidate_hash. The coordinator
        -- can also include the attempt context alongside the required plan hash.
        WHEN r.review_kind='plan' THEN r.candidate_hash=a.plan_hash AND length(trim(a.plan_hash))>0
          AND json_type(r.handoff_json,'$.plan_hash')='text'
          AND NOT EXISTS(SELECT 1 FROM json_each(r.handoff_json) h
            WHERE h.type NOT IN ('text','null') OR CASE h.key
              WHEN 'plan_hash' THEN h.value IS NOT a.plan_hash
              WHEN 'task_id' THEN h.value IS NOT a.task_id
              WHEN 'attempt_id' THEN h.value IS NOT a.id
              WHEN 'phase' THEN h.value IS NOT 'plan_review'
              WHEN 'candidate_hash' THEN h.value IS NOT a.candidate_hash
              ELSE 1 END)
        ELSE a.candidate_hash=r.candidate_hash AND (r.handoff_json IS NULL OR (
            json_extract(r.handoff_json,'$.task_id')=a.task_id
            AND json_extract(r.handoff_json,'$.attempt_id')=a.id
            AND json_extract(r.handoff_json,'$.candidate_hash')=a.candidate_hash
            AND json_extract(r.handoff_json,'$.plan_hash') IS a.plan_hash))
        END)
    AND NOT EXISTS(SELECT 1 FROM trip_repair_cycles WHERE review_request_id=r.id)
    AND NOT EXISTS(SELECT 1 FROM trip_review_resumes WHERE request_id=r.id)
    AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=r.attempt_id AND state='issued')
    AND NOT EXISTS(SELECT 1 FROM role_generations g LEFT JOIN sessions s ON s.role_generation_id=g.id
        WHERE g.attempt_id=r.attempt_id AND (g.status='launch_reserved' OR s.status='launch_reserved'
          OR CASE WHEN json_valid(s.invocation_input_json)
               THEN json_extract(s.invocation_input_json,'$.review_request_id')=r.id
               ELSE s.invocation_input_json IS NOT NULL END
          OR EXISTS(SELECT 1 FROM role_results rr WHERE rr.session_id=s.id
              AND CASE WHEN json_valid(rr.metadata_json)
                  THEN json_extract(rr.metadata_json,'$.review_request_id')=r.id ELSE 1 END))));

-- Order the full remaining history before matching a verdict or a retirement.
CREATE VIEW target_latest_requests AS
SELECT r.* FROM review_requests r
WHERE r.rowid=(SELECT max(x.rowid) FROM review_requests x
    JOIN target_relevant_requests q ON q.id IS x.id WHERE x.attempt_id=r.attempt_id);

-- This is the recorded source identity only. Physical ownership and quiescence
-- must still be established by the caller at the point of use.
CREATE VIEW target_source_heads AS
SELECT t.id AS task_id,t.version AS task_version,a.id AS attempt_id,
       w.id AS workspace_id,d.generation AS workspace_generation,
       o.branch,o.generation AS branch_generation,a.base_revision,o.head,
       r.freeze_id AS round_id,s.snapshot_id,s.candidate_hash,a.accepted_snapshot_id,
       v.id AS request_id,v.verdict,q.branch AS target_branch,a.candidate_hash IS NULL AS cleared
FROM tasks t JOIN attempts a ON a.task_id=t.id
JOIN task_workspace_plans q ON q.task_id=t.id AND q.reserved_base=a.base_revision
JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.base_revision=a.base_revision
JOIN delivery_workspaces d ON d.workspace_id=w.id
JOIN sealed_local_candidates s ON s.attempt_id=a.id
JOIN local_review_rounds r ON r.attempt_id=a.id AND r.snapshot_id=s.snapshot_id
    AND r.candidate_hash=s.candidate_hash AND r.commit_oid=o.head
JOIN freeze_intents f ON f.id=r.freeze_id AND f.attempt_id=a.id
    AND f.state='complete' AND f.result_snapshot_id=r.snapshot_id
LEFT JOIN target_latest_requests v ON v.attempt_id=a.id AND v.candidate_hash=s.candidate_hash
    AND v.review_kind IN ('code','final') AND v.delivery_state='finished'
WHERE NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=t.id AND n.rowid>a.rowid)
 AND NOT EXISTS(SELECT 1 FROM local_review_rounds n WHERE n.attempt_id=a.id AND n.rowid>r.rowid)
 AND (a.candidate_hash=s.candidate_hash OR (
    a.candidate_hash IS NULL AND a.accepted_snapshot_id IS NULL
    AND v.verdict IN ('request_changes','needs_rework')
    AND julianday(v.created_at)>=julianday(f.updated_at)
    AND json_valid(v.handoff_json)
    AND json_extract(v.handoff_json,'$.task_id')=t.id
    AND json_extract(v.handoff_json,'$.attempt_id')=a.id
    AND json_extract(v.handoff_json,'$.candidate_hash')=s.candidate_hash
    AND (json_type(v.handoff_json,'$.snapshot_id') IS NULL
         OR json_extract(v.handoff_json,'$.snapshot_id')=s.snapshot_id)
    AND (json_type(v.handoff_json,'$.round_id') IS NULL
         OR json_extract(v.handoff_json,'$.round_id')=r.freeze_id)
    AND NOT EXISTS(SELECT 1 FROM freeze_intents n WHERE n.attempt_id=a.id AND n.rowid>f.rowid)
 ));

-- Snapshot paid deliveries on owned task branches only at first install.
-- A delivered request can still settle or be replaced after the upgrade.
CREATE TABLE IF NOT EXISTS target_inherited_reviews AS
SELECT r.id, r.attempt_id, r.review_kind, r.candidate_hash, r.created_at, r.budget_spent_at,
       r.session_id, r.role_generation_id, r.settings_revision, r.operation_key,
       r.prompt_hash, r.handoff_hash, r.review_scope_hash, r.replacement_of, r.replacement_operation,
       r.delivery_state, r.verdict, r.updated_at
FROM (SELECT 1 WHERE NOT EXISTS (
    SELECT 1 FROM sqlite_schema WHERE type='table' AND name='target_operations'
)) AS first_install
CROSS JOIN task_branch_owners o
JOIN review_requests r ON r.attempt_id=o.attempt_id AND r.review_kind IN ('code','final')
WHERE o.state='owned' AND r.budget_spent_at BETWEEN r.created_at AND r.updated_at
  AND r.ambiguity_state='none'
  AND ((r.delivery_state IN ('delivered','abandoned') AND r.verdict IS NULL)
    OR (r.delivery_state='finished' AND r.verdict IS NOT NULL))
  AND EXISTS (SELECT 1 FROM local_review_rounds c WHERE c.attempt_id=o.attempt_id
      AND c.commit_oid=o.head AND c.candidate_hash=r.candidate_hash)
  AND NOT EXISTS (SELECT 1 FROM audit_events e WHERE e.operation_id=r.id AND e.event_code='target.admission');
CREATE UNIQUE INDEX IF NOT EXISTS target_inherited_request ON target_inherited_reviews(id);
CREATE TRIGGER IF NOT EXISTS target_inherited_reviews_insert BEFORE INSERT ON target_inherited_reviews
BEGIN SELECT RAISE(ABORT,'Inherited review evidence is sealed.'); END;
CREATE TRIGGER IF NOT EXISTS target_inherited_reviews_update BEFORE UPDATE ON target_inherited_reviews
BEGIN SELECT RAISE(ABORT,'Inherited review evidence is sealed.'); END;
CREATE TRIGGER IF NOT EXISTS target_inherited_reviews_delete BEFORE DELETE ON target_inherited_reviews
BEGIN SELECT RAISE(ABORT,'Inherited review evidence is sealed.'); END;

CREATE TABLE IF NOT EXISTS target_operations (
    sequence INTEGER PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    task_version INTEGER NOT NULL CHECK(task_version>0),
    action TEXT NOT NULL CHECK(action IN ('compare','verify','stop','approve','hold','release_hold','grant',
        'set_limit','link','cancel_link','inspect_integration','record_integration')),
    proposal_id TEXT REFERENCES target_proposals(proposal_id),
    stops_operation_id TEXT REFERENCES target_operations(operation_id),
    request_hash TEXT NOT NULL CHECK(length(request_hash)=64),
    state TEXT NOT NULL CHECK(state IN ('pending','applied','refused','stopped','interrupted','uncertain')),
    result_json TEXT CHECK(result_json IS NULL OR json_valid(result_json)),
    created_at TEXT NOT NULL,
    CHECK(action!='compare' OR proposal_id IS NULL),
    CHECK((action='stop')=(stops_operation_id IS NOT NULL)),
    CHECK(stops_operation_id!=operation_id),
    UNIQUE(operation_id,task_id,attempt_id,task_version)
);
CREATE UNIQUE INDEX IF NOT EXISTS target_pending ON target_operations(task_id)
    WHERE state IN ('pending','uncertain') AND action!='stop';
CREATE INDEX IF NOT EXISTS target_comparisons ON target_operations(task_id,sequence) WHERE action='compare';
CREATE VIEW IF NOT EXISTS target_latest_comparisons AS
SELECT op.* FROM target_operations op WHERE op.action='compare'
 AND op.sequence=(SELECT MAX(n.sequence) FROM target_operations n
                  WHERE n.task_id=op.task_id AND n.action='compare');

CREATE TABLE IF NOT EXISTS target_proposals (
    proposal_id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    task_version INTEGER NOT NULL,
    checkpoint_hash TEXT NOT NULL CHECK(length(checkpoint_hash)=64),
    workspace_id TEXT NOT NULL REFERENCES workspaces(id),
    workspace_generation TEXT NOT NULL CHECK(length(workspace_generation)=64),
    branch TEXT NOT NULL,
    branch_generation TEXT NOT NULL,
    base_revision TEXT NOT NULL,
    head TEXT NOT NULL,
    round_id TEXT NOT NULL REFERENCES local_review_rounds(freeze_id),
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    candidate_hash TEXT NOT NULL CHECK(length(candidate_hash)=64),
    accepted_snapshot_id TEXT REFERENCES snapshots(id),
    request_id TEXT REFERENCES review_requests(id),
    verdict TEXT CHECK(verdict IN ('approved','request_changes','needs_rework')),
    cleared INTEGER NOT NULL CHECK(cleared IN (0,1)),
    prior_hold TEXT,
    target_branch TEXT NOT NULL,
    target_oid TEXT NOT NULL CHECK(length(target_oid)=40),
    combined_tree TEXT CHECK(length(combined_tree)=40),
    CHECK((request_id IS NULL)=(verdict IS NULL)),
    CHECK(cleared=0 OR (request_id IS NOT NULL AND verdict!='approved'
        AND accepted_snapshot_id IS NULL AND prior_hold IS NOT NULL AND length(prior_hold)>0)),
    FOREIGN KEY(proposal_id,task_id,attempt_id,task_version)
        REFERENCES target_operations(operation_id,task_id,attempt_id,task_version),
    UNIQUE(proposal_id,task_id)
);

-- A pause or a grant may change the task version. Compare it separately
-- during admission, without invalidating the historical parking proof.
CREATE VIEW IF NOT EXISTS target_bound_sources AS
SELECT p.*,s.task_version AS live_version FROM target_proposals p
JOIN target_source_heads s USING(task_id,attempt_id,workspace_id,workspace_generation,
    branch,branch_generation,base_revision,head,round_id,snapshot_id,candidate_hash,target_branch,cleared)
WHERE s.accepted_snapshot_id IS p.accepted_snapshot_id
 AND s.request_id IS p.request_id AND s.verdict IS p.verdict;

CREATE TABLE IF NOT EXISTS target_links (
    link_id TEXT PRIMARY KEY NOT NULL REFERENCES target_operations(operation_id),
    proposal_id TEXT NOT NULL,
    root_task_id TEXT NOT NULL REFERENCES tasks(id),
    source_task_id TEXT NOT NULL,
    successor_task_id TEXT NOT NULL UNIQUE REFERENCES tasks(id),
    successor_version INTEGER NOT NULL CHECK(successor_version>0),
    disposition TEXT NOT NULL CHECK(disposition IN ('held','consumed','retired')),
    consumed_attempt_id TEXT UNIQUE REFERENCES attempts(id),
    spent INTEGER NOT NULL CHECK(spent>=0),
    reserved INTEGER NOT NULL CHECK(reserved>=0),
    delivery_cap INTEGER CHECK(delivery_cap>0),
    used_repairs INTEGER NOT NULL CHECK(used_repairs>=0),
    extra_repairs INTEGER NOT NULL CHECK(extra_repairs>=0),
    CHECK(successor_task_id NOT IN (source_task_id,root_task_id)),
    CHECK((disposition='consumed')=(consumed_attempt_id IS NOT NULL)),
    FOREIGN KEY(proposal_id,source_task_id) REFERENCES target_proposals(proposal_id,task_id),
    UNIQUE(link_id,proposal_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS target_active_successor ON target_links(source_task_id)
    WHERE disposition!='retired';
CREATE TRIGGER IF NOT EXISTS target_link_lineage BEFORE INSERT ON target_links
WHEN NEW.disposition!='held'
 OR NOT EXISTS(SELECT 1 FROM tasks parent JOIN tasks child ON child.project_id=parent.project_id
    JOIN target_operations op ON op.operation_id=NEW.link_id AND op.action='link'
       AND op.proposal_id=NEW.proposal_id AND op.task_id=parent.id
    JOIN target_bound_sources p ON p.proposal_id=op.proposal_id AND p.attempt_id=op.attempt_id
    JOIN target_latest_comparisons c ON c.operation_id=p.proposal_id AND c.state='applied'
    WHERE parent.id=NEW.source_task_id AND child.id=NEW.successor_task_id
      AND child.version=NEW.successor_version)
 OR EXISTS(SELECT 1 FROM attempts WHERE task_id=NEW.successor_task_id)
 OR EXISTS(SELECT 1 FROM target_links WHERE source_task_id=NEW.successor_task_id)
 OR NOT (NEW.root_task_id=NEW.source_task_id AND NOT EXISTS(
            SELECT 1 FROM target_links WHERE successor_task_id=NEW.source_task_id)
      OR EXISTS(SELECT 1 FROM target_links WHERE successor_task_id=NEW.source_task_id
          AND root_task_id=NEW.root_task_id AND disposition='consumed'))
BEGIN SELECT RAISE(ABORT,'Link an unused draft to the current source task'); END;

CREATE TABLE IF NOT EXISTS target_residuals (
    link_id TEXT NOT NULL REFERENCES target_links(link_id),
    review_kind TEXT NOT NULL CHECK(review_kind IN ('plan','code','final')),
    initial_left INTEGER NOT NULL CHECK(initial_left>=0),
    extension_left INTEGER NOT NULL CHECK(extension_left>=0),
    spent INTEGER NOT NULL CHECK(spent>=0),
    reserved INTEGER NOT NULL CHECK(reserved>=0),
    PRIMARY KEY(link_id,review_kind)
);
CREATE TABLE IF NOT EXISTS target_grants (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES target_operations(operation_id),
    proposal_id TEXT NOT NULL REFERENCES target_proposals(proposal_id),
    quote_version INTEGER NOT NULL CHECK(quote_version>0),
    link_id TEXT,
    plan INTEGER NOT NULL DEFAULT 0 CHECK(plan>=0),
    code INTEGER NOT NULL DEFAULT 0 CHECK(code>=0),
    final_review INTEGER NOT NULL DEFAULT 0 CHECK(final_review>=0),
    delivery_cap INTEGER CHECK(delivery_cap>0),
    disposition TEXT NOT NULL CHECK(disposition IN ('proposed','linked','consumed','retired')),
    consumed_attempt_id TEXT REFERENCES attempts(id),
    CHECK((delivery_cap IS NULL)=(plan>0 OR code>0 OR final_review>0)),
    CHECK(disposition='retired' OR (disposition='proposed')=(link_id IS NULL)),
    CHECK((disposition='consumed')=(consumed_attempt_id IS NOT NULL)),
    FOREIGN KEY(link_id,proposal_id) REFERENCES target_links(link_id,proposal_id)
);
CREATE INDEX IF NOT EXISTS target_proposal_grants ON target_grants(proposal_id,disposition);
CREATE TRIGGER IF NOT EXISTS target_grant_scope BEFORE INSERT ON target_grants
WHEN NEW.disposition NOT IN ('proposed','linked')
 OR NOT EXISTS(SELECT 1 FROM target_operations op JOIN target_proposals p ON p.proposal_id=op.proposal_id
    WHERE op.operation_id=NEW.operation_id AND op.proposal_id=NEW.proposal_id
      AND op.task_id=p.task_id AND op.attempt_id=p.attempt_id
      AND op.action=CASE WHEN NEW.delivery_cap IS NULL THEN 'grant' ELSE 'set_limit' END)
 OR (NEW.link_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM target_links
    WHERE link_id=NEW.link_id AND disposition='held'))
BEGIN SELECT RAISE(ABORT,'Review the current proposal before adding capacity'); END;

CREATE TRIGGER IF NOT EXISTS target_operation_transition BEFORE UPDATE ON target_operations
WHEN OLD.state NOT IN ('pending','uncertain')
 OR (OLD.sequence,OLD.operation_id,OLD.task_id,OLD.attempt_id,OLD.task_version,OLD.action,
     OLD.proposal_id,OLD.stops_operation_id,OLD.request_hash,OLD.created_at) IS NOT
    (NEW.sequence,NEW.operation_id,NEW.task_id,NEW.attempt_id,NEW.task_version,NEW.action,
     NEW.proposal_id,NEW.stops_operation_id,NEW.request_hash,NEW.created_at)
 OR (OLD.state='uncertain' AND NEW.state='pending')
BEGIN SELECT RAISE(ABORT,'Target operation cannot be replayed'); END;
CREATE TRIGGER IF NOT EXISTS target_proposal_fixed BEFORE UPDATE ON target_proposals
BEGIN SELECT RAISE(ABORT,'Target comparison is immutable'); END;
CREATE TRIGGER IF NOT EXISTS target_residual_fixed BEFORE UPDATE ON target_residuals
BEGIN SELECT RAISE(ABORT,'Inherited review capacity is immutable'); END;
CREATE TRIGGER IF NOT EXISTS target_link_transition BEFORE UPDATE ON target_links
WHEN OLD.disposition!='held' OR NEW.disposition='held'
 OR (NEW.disposition='consumed' AND NOT EXISTS(SELECT 1 FROM attempts
     WHERE id=NEW.consumed_attempt_id AND task_id=OLD.successor_task_id))
 OR (NEW.disposition='retired' AND EXISTS(SELECT 1 FROM attempts WHERE task_id=OLD.successor_task_id))
 OR (OLD.link_id,OLD.proposal_id,OLD.root_task_id,OLD.source_task_id,OLD.successor_task_id,
     OLD.successor_version,OLD.spent,OLD.reserved,OLD.delivery_cap,OLD.used_repairs,OLD.extra_repairs)
 IS NOT (NEW.link_id,NEW.proposal_id,NEW.root_task_id,NEW.source_task_id,NEW.successor_task_id,
     NEW.successor_version,NEW.spent,NEW.reserved,NEW.delivery_cap,NEW.used_repairs,NEW.extra_repairs)
BEGIN SELECT RAISE(ABORT,'Target link cannot be reassigned'); END;
CREATE TRIGGER IF NOT EXISTS target_grant_transition BEFORE UPDATE ON target_grants
WHEN NOT ((OLD.disposition='proposed' AND NEW.disposition IN ('linked','retired'))
       OR (OLD.disposition='linked' AND NEW.disposition IN ('consumed','retired')))
 OR (OLD.link_id IS NOT NULL AND OLD.link_id IS NOT NEW.link_id)
 OR (NEW.disposition='consumed' AND NOT EXISTS(SELECT 1 FROM target_links
     WHERE link_id=NEW.link_id AND consumed_attempt_id=NEW.consumed_attempt_id))
 OR (OLD.operation_id,OLD.proposal_id,OLD.quote_version,OLD.plan,OLD.code,OLD.final_review,OLD.delivery_cap)
 IS NOT (NEW.operation_id,NEW.proposal_id,NEW.quote_version,NEW.plan,NEW.code,NEW.final_review,NEW.delivery_cap)
BEGIN SELECT RAISE(ABORT,'Target grant cannot be reassigned'); END;

CREATE TRIGGER IF NOT EXISTS state_revision_target_operations_insert AFTER INSERT ON target_operations
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_operations_update AFTER UPDATE ON target_operations
WHEN OLD.state IS NOT NEW.state OR OLD.result_json IS NOT NEW.result_json
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_proposals_insert AFTER INSERT ON target_proposals
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_links_insert AFTER INSERT ON target_links
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_links_update AFTER UPDATE ON target_links
WHEN OLD.disposition IS NOT NEW.disposition OR OLD.consumed_attempt_id IS NOT NEW.consumed_attempt_id
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_residuals_insert AFTER INSERT ON target_residuals
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_grants_insert AFTER INSERT ON target_grants
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_grants_update AFTER UPDATE ON target_grants
WHEN OLD.disposition IS NOT NEW.disposition OR OLD.link_id IS NOT NEW.link_id
 OR OLD.consumed_attempt_id IS NOT NEW.consumed_attempt_id
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER IF NOT EXISTS target_operations_keep BEFORE DELETE ON target_operations
BEGIN SELECT RAISE(ABORT,'Keep target operations'); END;
CREATE TRIGGER IF NOT EXISTS target_proposals_keep BEFORE DELETE ON target_proposals
BEGIN SELECT RAISE(ABORT,'Keep target comparisons'); END;
CREATE TRIGGER IF NOT EXISTS target_links_keep BEFORE DELETE ON target_links
BEGIN SELECT RAISE(ABORT,'Keep target links'); END;
CREATE TRIGGER IF NOT EXISTS target_residuals_keep BEFORE DELETE ON target_residuals
BEGIN SELECT RAISE(ABORT,'Keep inherited review capacity'); END;
CREATE TRIGGER IF NOT EXISTS target_grants_keep BEFORE DELETE ON target_grants
BEGIN SELECT RAISE(ABORT,'Keep target grants'); END;

-- The operation receipt remains readable without decoding private comparison data.
CREATE TABLE IF NOT EXISTS target_evidence (
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES target_operations(operation_id),
    proposal_id TEXT NOT NULL REFERENCES target_proposals(proposal_id),
    checkpoint_hash TEXT NOT NULL CHECK(length(checkpoint_hash)=64),
    restore_id TEXT,
    digest TEXT NOT NULL CHECK(length(digest)=64),
    proof_json TEXT NOT NULL CHECK(length(CAST(proof_json AS BLOB))<=16777216 AND json_valid(proof_json))
);
CREATE TRIGGER IF NOT EXISTS target_evidence_scope BEFORE INSERT ON target_evidence
WHEN NOT EXISTS(SELECT 1 FROM target_operations o JOIN target_proposals p
    ON p.task_id=o.task_id AND p.attempt_id=o.attempt_id AND p.proposal_id=NEW.proposal_id
    WHERE o.operation_id=NEW.operation_id AND o.state='pending'
      AND p.checkpoint_hash=NEW.checkpoint_hash
      AND (CASE WHEN o.action='compare' THEN o.operation_id ELSE o.proposal_id END)=p.proposal_id)
 OR EXISTS(SELECT 1 FROM recovery_records WHERE id='database-restore-hold' AND state='attention_required')
BEGIN SELECT RAISE(ABORT,'Review the current target operation'); END;
CREATE TRIGGER IF NOT EXISTS target_evidence_fixed BEFORE UPDATE ON target_evidence
BEGIN SELECT RAISE(ABORT,'Target evidence is immutable'); END;
CREATE TRIGGER IF NOT EXISTS target_evidence_keep BEFORE DELETE ON target_evidence
BEGIN SELECT RAISE(ABORT,'Keep target evidence'); END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_evidence_insert AFTER INSERT ON target_evidence
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Protect stale callers even when a source has unused reviews or no cap.
CREATE VIEW IF NOT EXISTS target_frozen_attempts AS
SELECT a.id FROM attempts a JOIN target_links l ON l.source_task_id=a.task_id
WHERE l.disposition!='retired'
UNION ALL
SELECT a.id FROM attempts a JOIN target_links l ON l.successor_task_id=a.task_id
WHERE l.disposition!='consumed';

CREATE TRIGGER IF NOT EXISTS target_attempt_fence BEFORE INSERT ON attempts
WHEN EXISTS(SELECT 1 FROM target_links WHERE source_task_id=NEW.task_id AND disposition!='retired')
 OR EXISTS(SELECT 1 FROM target_links WHERE successor_task_id=NEW.task_id AND disposition='retired')
BEGIN SELECT RAISE(ABORT,'Choose the current linked task.'); END;

CREATE TRIGGER IF NOT EXISTS target_budget_fence BEFORE UPDATE ON review_budgets
WHEN OLD.attempt_id IN (SELECT id FROM target_frozen_attempts)
BEGIN SELECT RAISE(ABORT,'Change the review allowance on the current linked task.'); END;

CREATE TRIGGER IF NOT EXISTS target_limit_insert BEFORE INSERT ON trip_review_limits
WHEN EXISTS(SELECT 1 FROM target_links WHERE source_task_id=NEW.task_id AND disposition!='retired')
BEGIN SELECT RAISE(ABORT,'Change the limit on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_limit_update BEFORE UPDATE ON trip_review_limits
WHEN EXISTS(SELECT 1 FROM target_links WHERE source_task_id=OLD.task_id AND disposition!='retired')
BEGIN SELECT RAISE(ABORT,'Change the limit on the current linked task.'); END;

DROP TRIGGER IF EXISTS trip_followup_candidate;
CREATE TRIGGER trip_followup_candidate BEFORE INSERT ON review_requests
WHEN NEW.review_kind='final' AND NEW.delivery_state IN ('reserved','launching')
 AND EXISTS(SELECT 1 FROM trip_final_recheck_receipts WHERE attempt_id=NEW.attempt_id)
 AND NOT EXISTS(SELECT 1 FROM trip_review_balances b JOIN attempts a ON a.id=b.attempt_id
    WHERE b.attempt_id=NEW.attempt_id AND b.review_kind='final'
      AND (b.initial_left+b.extension_left>0 OR (b.followup AND NEW.candidate_hash=a.candidate_hash)))
BEGIN SELECT RAISE(ABORT,'Add a final review for the changed candidate.'); END;

CREATE TRIGGER IF NOT EXISTS target_request_fence BEFORE INSERT ON review_requests
WHEN NEW.attempt_id IN (SELECT id FROM target_frozen_attempts)
 OR (NEW.delivery_state IN ('reserved','launching') AND EXISTS(
     SELECT 1 FROM attempts a JOIN trip_review_limits l ON l.task_id=a.task_id
     JOIN trip_review_usage u ON u.task_id=a.task_id WHERE a.id=NEW.attempt_id
       AND u.spent+u.reserved>=l.delivery_cap))
BEGIN SELECT RAISE(ABORT,'Check the current task and its review limit.'); END;
CREATE TRIGGER IF NOT EXISTS target_retry_fence BEFORE UPDATE OF delivery_state,budget_spent_at ON review_requests
WHEN OLD.attempt_id IN (SELECT id FROM target_frozen_attempts)
 AND (NEW.delivery_state IS NOT OLD.delivery_state OR NEW.budget_spent_at IS NOT OLD.budget_spent_at)
BEGIN SELECT RAISE(ABORT,'This review belongs to a previous task.'); END;

CREATE TRIGGER IF NOT EXISTS target_review_resume BEFORE INSERT ON trip_review_resumes
WHEN EXISTS(SELECT 1 FROM review_requests r JOIN attempts a ON a.id=r.attempt_id
    JOIN trip_review_usage u ON u.task_id=a.task_id
    LEFT JOIN trip_review_limits l ON l.task_id=a.task_id
    WHERE r.id=NEW.request_id AND (a.id IN (SELECT id FROM target_frozen_attempts)
       OR u.spent+u.reserved+(1-NEW.dedicated)>l.delivery_cap))
BEGIN SELECT RAISE(ABORT,'Check the current task and its review limit before resuming.'); END;
CREATE TRIGGER IF NOT EXISTS target_repair_fence BEFORE INSERT ON final_repair_rechecks
WHEN NEW.attempt_id IN (SELECT id FROM target_frozen_attempts)
BEGIN SELECT RAISE(ABORT,'Request a repair on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_role_fence BEFORE INSERT ON role_generations
WHEN NEW.attempt_id IN (SELECT id FROM target_frozen_attempts)
BEGIN SELECT RAISE(ABORT,'Start roles on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_permit_fence BEFORE INSERT ON launch_permits
WHEN NEW.attempt_id IN (SELECT id FROM target_frozen_attempts)
BEGIN SELECT RAISE(ABORT,'Start roles on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_session_fence BEFORE INSERT ON sessions
WHEN EXISTS(SELECT 1 FROM role_generations WHERE id=NEW.role_generation_id
            AND attempt_id IN (SELECT id FROM target_frozen_attempts))
BEGIN SELECT RAISE(ABORT,'Start sessions on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_resume_fence BEFORE INSERT ON resume_invocations
WHEN EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            WHERE s.id=NEW.session_id AND g.attempt_id IN (SELECT id FROM target_frozen_attempts))
BEGIN SELECT RAISE(ABORT,'Resume roles on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_role_restart BEFORE UPDATE OF status ON role_generations
WHEN NEW.status IN ('launch_reserved','running') AND OLD.status!=NEW.status
 AND OLD.attempt_id IN (SELECT id FROM target_frozen_attempts)
BEGIN SELECT RAISE(ABORT,'Restart roles on the current linked task.'); END;
CREATE TRIGGER IF NOT EXISTS target_session_restart BEFORE UPDATE OF status,desired_running,transcript_epoch ON sessions
WHEN ((NEW.status IN ('launch_reserved','running') AND NEW.status!=OLD.status)
 OR NEW.desired_running>OLD.desired_running OR NEW.transcript_epoch IS NOT OLD.transcript_epoch)
 AND EXISTS(SELECT 1 FROM role_generations WHERE id=OLD.role_generation_id
            AND attempt_id IN (SELECT id FROM target_frozen_attempts))
BEGIN SELECT RAISE(ABORT,'Restart sessions on the current linked task.'); END;

-- Parking is a live projection. The frozen proposal supplies the sealed
-- identity even when the verdict consumer has cleared attempts.candidate_hash.
DROP TRIGGER IF EXISTS target_source_readmission;
DROP VIEW IF EXISTS parkable_claims;
DROP VIEW IF EXISTS target_parking_sources;
DROP VIEW IF EXISTS target_interrupted_reviews;
DROP VIEW IF EXISTS target_link_versions;
DROP VIEW IF EXISTS target_queue_steps;

-- Keep invalid events in the sequence. A missing receipt, duplicate version
-- or unrelated edit must not disappear between two legitimate commands.
CREATE VIEW target_queue_steps AS
SELECT e.entity_id AS task_id,e.new_version AS version,e.operation_id,e.sequence,
 CASE WHEN r.operation_id IS NOT NULL AND e.actor_kind='human'
       AND length(trim(e.operation_id))>0 AND length(r.request_hash)=64
       AND r.request_hash NOT GLOB '*[^0-9a-f]*'
       AND json_extract(e.detail_json,'$.operation_id')=e.operation_id
       AND json_extract(e.detail_json,'$.entity_kind')='task'
       AND json_extract(e.detail_json,'$.entity_id')=e.entity_id
       AND json_type(e.detail_json,'$.version')='integer'
       AND json_extract(e.detail_json,'$.version')=e.new_version
       AND json_type(e.detail_json,'$.detail')='object'
 THEN CASE json_extract(e.detail_json,'$.state')
   WHEN 'ready' THEN CASE
     WHEN e.actor_id IS NULL AND json_extract(e.detail_json,'$.detail')='{}' THEN 'queue'
     WHEN e.actor_id IS NULL AND json_type(e.detail_json,'$.detail.task_access')='true'
       AND json_type(e.detail_json,'$.detail.checkout_authorization') IS NULL
       AND json_extract(e.detail_json,'$.detail.grant_id')=e.operation_id
       AND json_extract(e.detail_json,'$.detail.scope_hash')=g.scope_hash
       AND length(g.scope_hash)=64 AND g.scope_hash NOT GLOB '*[^0-9a-f]*'
       AND g.ready_version=e.new_version THEN 'authorize' END
   WHEN 'start_requested' THEN CASE
     WHEN json_extract(e.detail_json,'$.detail.start_id')=e.operation_id
       AND ((e.actor_id IS NULL AND json_type(e.detail_json,'$.detail.mobile') IS NULL)
         OR (e.actor_id GLOB 'mobile:?*' AND r.actor_key GLOB 'mobile-start:?*'
           AND json_extract(e.detail_json,'$.detail.mobile.key.feature')='start'
           AND json_extract(e.detail_json,'$.detail.mobile.key.target.kind')='task'
           AND json_extract(e.detail_json,'$.detail.mobile.key.target.task')=e.entity_id
           AND json_extract(e.detail_json,'$.detail.mobile.key.project')=t.project_id
           AND json_extract(e.detail_json,'$.detail.mobile.version')=e.new_version-1
           AND json_extract(e.detail_json,'$.detail.mobile.marker.kind')='start'
           AND length(json_extract(e.detail_json,'$.detail.mobile.marker.scope_hash'))=64))
       THEN 'start' END
   WHEN 'start_withdrawn' THEN CASE WHEN e.actor_id IS NULL
       AND json_type(e.detail_json,'$.detail.knowledge_preview_required') IS NULL THEN 'withdraw' END
   WHEN 'task_access_revoked' THEN CASE WHEN e.actor_id IS NULL
       AND json_type(e.detail_json,'$.detail.knowledge_preview_required')='false' THEN 'revoke' END
 END END AS action,
 json_extract(e.detail_json,'$.detail.start_id') AS start_id,
 json_extract(e.detail_json,'$.detail.grant_id') AS grant_id,
 g.state AS grant_state,g.attempt_id AS grant_attempt
FROM (SELECT entity_id,new_version,operation_id,rowid AS sequence,actor_id,actor_kind,
             CASE WHEN json_valid(detail_json) THEN detail_json END AS detail_json
      FROM audit_events WHERE entity_kind='task' AND event_code='human.command.applied') e
JOIN tasks t ON t.id=e.entity_id
LEFT JOIN operation_receipts r ON r.operation_id=e.operation_id AND r.result_json=e.detail_json
 AND r.operation_kind=CASE WHEN e.actor_id IS NULL THEN 'human_command' ELSE 'mobile_companion' END
 AND r.actor_key=CASE WHEN e.actor_id IS NULL THEN 'human_control'
     ELSE json_extract(e.detail_json,'$.detail.mobile.actor') END
LEFT JOIN task_access_grants g ON g.task_id=e.entity_id AND g.id=e.operation_id;

-- The audited prefix ends at the last approval. Reservation and interrupted
-- preparation each advance the task separately, without another human command.
CREATE VIEW target_link_versions AS
WITH edges AS (
 SELECT l.link_id,l.successor_version,l.consumed_attempt_id,t.id AS task_id,t.lifecycle,t.ready_at,
        CASE WHEN t.lifecycle='in_progress' THEN
          (SELECT max(new_version) FROM audit_events WHERE entity_kind='task' AND entity_id=t.id
             AND event_code='human.command.applied') ELSE t.version END AS approved_version,
        p.target_branch,p.target_oid
 FROM target_links l JOIN tasks t ON t.id=l.successor_task_id
 JOIN target_proposals p ON p.proposal_id=l.proposal_id
 WHERE l.disposition!='retired' AND t.archived_at IS NULL
   AND (t.lifecycle IN ('backlog','ready') OR (l.disposition='consumed' AND t.lifecycle='in_progress'))
   AND t.knowledge_selection_json IS NULL AND t.knowledge_preparation_json IS NULL
   AND NOT EXISTS(SELECT 1 FROM target_operations o WHERE o.task_id=t.id AND o.state IN ('pending','uncertain'))
)
SELECT v.link_id,v.approved_version,
       v.lifecycle='backlog' AND v.ready_at IS NULL AND v.consumed_attempt_id IS NULL
       AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=v.task_id)
       AND NOT EXISTS(SELECT 1 FROM claims WHERE task_id=v.task_id)
       AND NOT EXISTS(SELECT 1 FROM task_workspace_plans WHERE task_id=v.task_id AND reserved_base IS NOT NULL)
       AND NOT EXISTS(SELECT 1 FROM target_operations WHERE task_id=v.task_id)
       AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=v.task_id
           AND (state!='revoked' OR attempt_id IS NOT NULL)) AS unused
FROM edges v LEFT JOIN task_start_requests s ON s.task_id=v.task_id
WHERE (v.lifecycle='backlog' AND v.approved_version=v.successor_version AND s.task_id IS NULL
       AND NOT EXISTS(SELECT 1 FROM target_queue_steps WHERE task_id=v.task_id AND version>v.successor_version)
       AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=v.task_id))
   -- A pinned first reservation proves only the original one-step path.
   -- It cannot supply a missing step in a later approval or withdrawal.
   OR (v.lifecycle='ready' AND v.approved_version=v.successor_version+1 AND s.task_id IS NULL
       AND NOT EXISTS(SELECT 1 FROM task_access_grants WHERE task_id=v.task_id)
       AND NOT EXISTS(SELECT 1 FROM target_queue_steps WHERE task_id=v.task_id AND version>v.successor_version)
       AND EXISTS(SELECT 1 FROM attempts a JOIN task_workspace_plans q ON q.task_id=a.task_id
           WHERE a.task_id=v.task_id AND a.status='workspace_reserved' AND a.parent_attempt_id IS NULL
             AND a.setup_operation_id IS NULL AND a.base_revision=v.target_oid
             AND q.branch=v.target_branch AND q.reviewed_base=v.target_oid AND q.reserved_base=v.target_oid))
   OR (v.approved_version>v.successor_version
       AND (v.lifecycle='in_progress' OR (v.lifecycle='ready')=(v.ready_at IS NOT NULL))
       AND EXISTS(SELECT 1 FROM task_workflow_selections w JOIN task_workspace_plans q ON q.task_id=w.task_id
           JOIN task_starting_branches b ON b.task_id=w.task_id
           WHERE w.task_id=v.task_id AND w.family='trip' AND w.workspace_mode='isolated_worktree'
             AND w.allow_parallel=0 AND w.admission_state='draft' AND w.admitted_task_version IS NULL
             AND w.selection_revision=1 AND w.preset='single_agent' AND w.reviewer_profile_revision_id IS NULL
             AND q.explicit_review=0 AND q.branch=v.target_branch AND q.reviewed_base=v.target_oid
             AND b.branch=q.branch AND b.selected_tip=q.reviewed_base)
       AND (SELECT count(*)=v.approved_version-v.successor_version
              AND count(DISTINCT operation_id)=count(*)
              AND count(*) FILTER (WHERE action='authorize')=
                  (SELECT count(*) FROM task_access_grants WHERE task_id=v.task_id)
              AND min(CASE WHEN version=v.successor_version+position AND
                CASE action
                  WHEN 'queue' THEN prior IN ('initial','withdraw','revoke')
                  WHEN 'start' THEN prior IN ('initial','withdraw','revoke','queue')
                  WHEN 'withdraw' THEN prior='start' AND start_id=prior_id
                  WHEN 'authorize' THEN prior IN ('initial','withdraw','revoke') AND
                    CASE WHEN version<v.approved_version THEN grant_state='revoked' AND grant_attempt IS NULL
                         WHEN v.lifecycle='ready' THEN grant_state='queued' AND grant_attempt IS NULL
                         ELSE grant_state='active' AND grant_attempt=v.consumed_attempt_id END
                  WHEN 'revoke' THEN prior='authorize' AND grant_id=prior_id END
                AND (version<v.approved_version OR
                  ((v.lifecycle='backlog')=(action IN ('withdraw','revoke'))
                   AND CASE WHEN action='start' AND v.lifecycle='ready'
                     THEN s.version=version AND s.start_id=operation_id AND s.branch=v.target_branch
                       AND length(s.scope_hash)=64 AND s.scope_hash NOT GLOB '*[^0-9a-f]*'
                     ELSE s.task_id IS NULL END))
                THEN 1 ELSE 0 END)=1
            FROM (SELECT h.*,row_number() OVER queue AS position,
                      lag(action,1,'initial') OVER queue AS prior,lag(operation_id) OVER queue AS prior_id
                  FROM target_queue_steps h WHERE h.task_id=v.task_id AND h.version>v.successor_version
                  WINDOW queue AS (ORDER BY sequence))));

-- Project only the interrupted turn saved by this comparison. Placement
-- authenticates the command, closure, process inventory and digests in Rust.
CREATE VIEW target_interrupted_reviews AS
SELECT b.proposal_id,r.id AS request_id,x.id AS session_id,i.id AS invocation_id,
       json_extract(e.proof_json,'$.comparison.retirement.turn.recovered') AS recovered
FROM target_proposals b
JOIN target_evidence e ON e.operation_id=b.proposal_id AND e.proposal_id=b.proposal_id
 AND e.checkpoint_hash=b.checkpoint_hash
JOIN review_requests r ON r.attempt_id=b.attempt_id AND r.candidate_hash=b.candidate_hash
 AND r.id=json_extract(e.proof_json,'$.comparison.retirement.request')
JOIN sessions x ON x.id=r.session_id AND x.role_generation_id=r.role_generation_id
 AND x.id=json_extract(e.proof_json,'$.comparison.retirement.turn.session')
 AND x.role_generation_id=json_extract(e.proof_json,'$.comparison.retirement.turn.generation')
 AND x.transcript_epoch=json_extract(e.proof_json,'$.comparison.retirement.turn.epoch')
LEFT JOIN resume_invocations i ON i.session_id=x.id AND i.transcript_epoch=x.transcript_epoch
 AND i.resume_ordinal=x.resume_count
WHERE b.request_id IS NULL AND b.cleared=0 AND r.delivery_state='abandoned' AND r.verdict IS NULL
 AND r.budget_spent_at IS NOT NULL AND x.capture_error IS NULL
 AND i.id IS json_extract(e.proof_json,'$.comparison.retirement.turn.invocation')
 AND i.prior_transcript_epoch IS json_extract(e.proof_json,'$.comparison.retirement.turn.prior')
 AND ((i.id IS NULL AND x.resume_count=0) OR i.state IN ('exited','delivery_unknown'))
 AND (json_extract(e.proof_json,'$.comparison.retirement.turn.coordinated')=0
      OR EXISTS(SELECT 1 FROM final_repair_rechecks f JOIN audit_events a
          ON a.entity_id=f.attempt_id AND a.entity_kind='attempt' AND a.actor_kind='service'
          AND a.event_code='attempt.final_repair_recheck.closed' AND a.created_at=f.updated_at
          AND json_extract(a.detail_json,'$.closed_reason')=f.closed_reason
          WHERE f.review_request_id=r.id AND f.attempt_id=b.attempt_id AND f.state='closed'
            AND f.closed_reason='reviewer_exited_without_result' AND f.updated_at=r.updated_at
            AND f.spent_at=r.budget_spent_at AND f.candidate_snapshot_id=b.snapshot_id))
 AND (json_extract(e.proof_json,'$.comparison.retirement.turn.recovered')=0
      OR EXISTS(SELECT 1 FROM recovery_records h WHERE h.session_id=x.id AND h.attempt_id=b.attempt_id
          AND h.state='resolved_quiescent' AND h.resolved_at<=r.updated_at
          AND json_extract(h.detail_json,'$.verification.session_id')=x.id
          AND (i.id IS NULL OR (i.state='delivery_unknown' AND h.resolved_at>=i.updated_at))
          AND json_extract(x.exit_json,'$.source')='recorded_process_inventory_reconciled'));

CREATE VIEW target_parking_sources AS
SELECT b.*,l.link_id,l.disposition,l.successor_task_id
FROM target_links l
JOIN target_bound_sources b ON b.proposal_id=l.proposal_id AND b.task_id=l.source_task_id
JOIN target_latest_comparisons cmp ON cmp.operation_id=b.proposal_id AND cmp.state='applied'
JOIN target_operations op ON op.operation_id=l.link_id AND op.action='link'
 AND op.task_id=b.task_id AND op.attempt_id=b.attempt_id AND op.proposal_id=b.proposal_id
 AND op.sequence>cmp.sequence
JOIN tasks t ON t.id=b.task_id AND t.archived_at IS NULL
JOIN tasks child ON child.id=l.successor_task_id AND child.project_id=t.project_id
JOIN attempts a ON a.id=b.attempt_id AND a.task_id=t.id AND a.setup_operation_id IS NULL
JOIN snapshots snap ON snap.id=b.snapshot_id AND snap.original_base=b.base_revision AND snap.snapshot_base=b.head
JOIN freeze_intents f ON f.id=b.round_id AND f.kind='candidate'
WHERE l.disposition IN ('held','consumed')
 AND ((op.state='applied' AND json_extract(op.result_json,'$.state')='applied')
   OR (op.state='pending' AND l.disposition='held' AND json_type(op.result_json,'$.state') IS NULL))
 AND json_extract(op.result_json,'$.request.operation_id')=l.link_id
 AND json_extract(op.result_json,'$.request.proposal_id')=b.proposal_id
 AND json_extract(op.result_json,'$.request.target.project_id')=t.project_id
 AND json_extract(op.result_json,'$.request.target.task_id')=t.id
 AND json_extract(op.result_json,'$.request.target.attempt_id')=a.id
 AND json_extract(op.result_json,'$.request.target.task_version')=op.task_version
 AND json_extract(op.result_json,'$.request.decision.action')='link'
 AND op.task_version=b.task_version+(SELECT count(*) FROM target_grants g
     JOIN target_operations prior ON prior.operation_id=g.operation_id
     WHERE g.link_id=l.link_id AND prior.sequence<op.sequence)
 AND b.live_version=b.task_version+(SELECT count(*) FROM target_grants g WHERE g.link_id=l.link_id)
 AND ((l.disposition='held' AND child.archived_at IS NULL
       AND EXISTS(SELECT 1 FROM target_link_versions v WHERE v.link_id=l.link_id)
       AND ((child.lifecycle='backlog'
          AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=child.id))
         OR (child.lifecycle='ready'
          AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=child.id
            AND (n.status!='workspace_reserved' OR n.parent_attempt_id IS NOT NULL OR n.base_revision!=b.target_oid)))))
   OR (l.disposition='consumed' AND EXISTS(SELECT 1 FROM attempts n
       WHERE n.id=l.consumed_attempt_id AND n.task_id=child.id AND n.base_revision=b.target_oid)))
 AND NOT EXISTS(SELECT 1 FROM freeze_intents n WHERE n.attempt_id=a.id AND n.kind='candidate' AND n.rowid>f.rowid)
 AND NOT EXISTS(SELECT 1 FROM claims other WHERE other.attempt_id=a.id
     AND other.state IN ('reserved','launching','unknown','stopping'))
 AND (SELECT count(*) FROM claims active WHERE active.attempt_id=a.id AND active.state='running')=1
 AND NOT EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=t.id AND intent IS NOT NULL)
 AND NOT EXISTS(SELECT 1 FROM switch_intents WHERE attempt_id=a.id
     AND state NOT IN ('dispatched','completed','cancelled','rejected','superseded'))
 AND NOT EXISTS(SELECT 1 FROM task_access_grants g WHERE g.task_id=t.id
     AND g.state IN ('queued','active') AND g.attempt_id IS NOT a.id)
 AND NOT EXISTS(SELECT 1 FROM permission_requests r WHERE r.attempt_id=a.id
     AND r.consumed_at IS NULL AND r.delivery_state NOT IN ('expired','not_delivered')
     AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions n WHERE n.permission_request_id=r.id))
 AND NOT EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.kind!='transition_proposal'
     AND c.state IN ('requested','draining','held','recovery_required','switching'))
 AND NOT EXISTS(SELECT 1 FROM input_leases lease JOIN sessions x ON x.id=lease.session_id
     JOIN role_generations g ON g.id=x.role_generation_id WHERE g.attempt_id=a.id
       AND lease.revoked_at IS NULL AND julianday(lease.expires_at)>julianday('now'))
 AND NOT EXISTS(SELECT 1 FROM guidance_messages WHERE attempt_id=a.id
     AND state IN ('delivery_reserved','written_awaiting_submit','delivery_unknown','submitted'))
 AND NOT EXISTS(SELECT 1 FROM restart_candidates WHERE attempt_id=a.id
     AND state NOT IN ('resumed','released_fresh_dispatch','cancelled'))
 AND NOT EXISTS(SELECT 1 FROM implementation_lanes WHERE attempt_id=a.id AND required=1 AND state!='yielded')
 AND NOT EXISTS(SELECT 1 FROM role_results rr JOIN role_generations g ON g.id=rr.role_generation_id
     WHERE g.attempt_id=a.id AND rr.consumed_at IS NULL
       AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id))
 AND ((t.lifecycle='done' AND a.status='done' AND (a.human_acceptance_at IS NOT NULL
       OR EXISTS(SELECT 1 FROM locally_accepted_results l WHERE l.attempt_id=a.id))
       AND EXISTS(SELECT 1 FROM snapshots v WHERE v.id=b.accepted_snapshot_id AND v.complete=1
          AND v.attempt_id=a.id AND v.workspace_id=b.workspace_id AND v.candidate_head=b.head
          AND v.manifest_hash=b.candidate_hash))
   OR (t.lifecycle='awaiting_review' AND a.status='running' AND a.human_acceptance_at IS NULL
       AND a.phase IN ('awaiting_human','awaiting_human_review') AND b.cleared=0
       AND t.attention IN ('none','needs_human_review'))
   OR (t.lifecycle IN ('in_progress','awaiting_review') AND a.status='held' AND t.attention='paused'
       AND a.human_acceptance_at IS NULL
       AND (b.prior_hold IS NULL OR b.prior_hold IN ('needs_input','needs_review_budget',
           'needs_human_review','review_needs_rework','workflow.review_budget_exhausted'))
       AND EXISTS(SELECT 1 FROM controls c WHERE c.attempt_id=a.id AND c.kind='pause_now'
           AND c.state='finished' AND julianday(c.created_at)>=julianday(f.updated_at)
           AND NOT EXISTS(SELECT 1 FROM controls n WHERE n.attempt_id=a.id AND n.rowid>c.rowid
               AND n.kind IN ('continue','run_next','pause_now','cancel') AND n.state='finished'))))
 AND (EXISTS(SELECT 1 FROM target_latest_requests r
       JOIN sessions x ON x.id=r.session_id AND x.role_generation_id=r.role_generation_id
       JOIN role_generations g ON g.id=x.role_generation_id AND g.attempt_id=a.id
       WHERE r.attempt_id=a.id AND r.candidate_hash=b.candidate_hash AND r.budget_spent_at IS NOT NULL
         AND NOT EXISTS(SELECT 1 FROM workflow_run_bindings run WHERE run.attempt_id=a.id
             AND (run.family!='trip' OR run.definition_state!='available'))
         AND r.ambiguity_state IN ('none','human_abandoned_after_verified_quiescence')
         AND julianday(r.created_at)>=julianday(f.updated_at)
         AND json_valid(r.handoff_json)
         AND json_extract(r.handoff_json,'$.task_id')=t.id
         AND json_extract(r.handoff_json,'$.attempt_id')=a.id
         AND json_extract(r.handoff_json,'$.candidate_hash')=b.candidate_hash
         AND (json_type(r.handoff_json,'$.snapshot_id') IS NULL OR json_extract(r.handoff_json,'$.snapshot_id')=b.snapshot_id)
         AND (json_type(r.handoff_json,'$.round_id') IS NULL OR json_extract(r.handoff_json,'$.round_id')=b.round_id)
         AND x.status='exited' AND x.validation_cell IS NULL AND g.status='exited'
         AND g.config_revision=r.settings_revision
         AND ((r.review_kind='code' AND g.role='code_reviewer')
           OR (r.review_kind='final' AND g.role='final_verifier'))
         AND ((r.id=b.request_id AND r.ambiguity_state='none' AND (SELECT count(*) FROM role_results rr WHERE rr.session_id=x.id
             AND rr.role_generation_id=g.id AND rr.outcome=b.verdict AND rr.consumed_at IS NOT NULL
             AND json_extract(rr.metadata_json,'$.review_request_id')=r.id
             AND json_extract(rr.metadata_json,'$.review_kind')=r.review_kind
             AND json_extract(rr.metadata_json,'$.candidate_hash')=b.candidate_hash
             AND NOT EXISTS(SELECT 1 FROM role_result_supersessions WHERE role_result_id=rr.id))=1)
          OR (b.request_id IS NULL AND r.delivery_state='abandoned' AND r.verdict IS NULL
             AND (EXISTS(SELECT 1 FROM target_interrupted_reviews closed
                    WHERE closed.proposal_id=b.proposal_id AND closed.request_id=r.id)
               OR (r.ambiguity_state='none' AND EXISTS(SELECT 1 FROM audit_events d WHERE d.entity_kind='task' AND d.entity_id=t.id
               AND d.event_code='human.command.applied' AND d.actor_kind='human'
               AND json_extract(d.detail_json,'$.detail.decision.attempt_id')=a.id
               AND json_extract(d.detail_json,'$.detail.decision.action')='retire'
               AND json_extract(d.detail_json,'$.detail.effect.outcome')='review_retired'
               AND json_extract(d.detail_json,'$.detail.latest_review.id')=r.id
               AND json_extract(d.detail_json,'$.detail.candidate.freeze_id')=b.round_id
               AND json_extract(d.detail_json,'$.detail.candidate.snapshot_id')=b.snapshot_id)))
             AND NOT EXISTS(SELECT 1 FROM role_results WHERE session_id=x.id
               AND json_extract(metadata_json,'$.review_request_id')=r.id))))
   OR (b.cleared=0 AND b.request_id IS NULL AND EXISTS(
       SELECT 1 FROM workflow_run_bindings run JOIN workflow_result_bindings result USING(attempt_id)
       WHERE run.attempt_id=a.id AND run.family='single_agent' AND run.definition_state='available'
         AND result.snapshot_id=b.snapshot_id AND result.candidate_hash=b.candidate_hash
         AND result.state IN ('awaiting_human','accepted'))));

-- Keep the original place proof and all common quiescence checks. An active
-- link cannot fall back to the unlinked lifecycle rules if its proof changes.
CREATE VIEW parkable_claims AS
SELECT c.id,c.task_id,c.attempt_id,o.generation,
       json_array(o.generation,d.generation,o.head,s.snapshot_id,s.candidate_hash) AS proof
FROM claims c
JOIN tasks t ON t.id=c.task_id JOIN projects p ON p.id=t.project_id
JOIN attempts a ON a.id=c.attempt_id AND a.task_id=t.id
JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.state='ready'
JOIN delivery_workspaces d ON d.workspace_id=w.id
JOIN sealed_local_candidates s ON s.attempt_id=a.id
LEFT JOIN target_links link ON link.source_task_id=t.id AND link.disposition!='retired'
WHERE c.state='running' AND w.repository_identity=c.repository_identity AND p.repository_identity=w.repository_identity
 AND w.path!=p.repository_path AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_ownership')='owned_worktree'
 AND length(d.generation)=64 AND length(o.generation)>0 AND length(s.candidate_hash)=64
 AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_mode')='isolated_worktree'
 AND EXISTS(SELECT 1 FROM role_generations g WHERE g.attempt_id=a.id)
 AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
 AND (EXISTS(SELECT 1 FROM target_parking_sources linked
        WHERE linked.link_id=link.link_id AND linked.attempt_id=a.id
          AND linked.snapshot_id=s.snapshot_id AND linked.candidate_hash=s.candidate_hash
          AND p.internal_purpose IS NULL
          AND coalesce(json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.validation'),0)=0)
   OR (link.link_id IS NULL AND s.candidate_hash=a.candidate_hash
      AND ((t.lifecycle='awaiting_review' AND a.status='running' AND a.phase IN ('awaiting_human','awaiting_human_review')) OR
           (t.lifecycle='in_progress' AND a.status='rework_staging' AND c.parked_generation IS NOT NULL
            AND EXISTS(SELECT 1 FROM rework_intents i JOIN attempts child ON child.id=i.new_attempt_id
              WHERE i.parent_attempt_id=a.id AND i.state IN ('reserved','paused')
                AND child.task_id=t.id AND ((i.state='reserved' AND child.status='materialization_pending')
                  OR (i.state='paused' AND child.status='held')))) OR
           (t.lifecycle='done' AND a.status='done' AND (a.human_acceptance_at IS NOT NULL
             OR EXISTS(SELECT 1 FROM locally_accepted_results l WHERE l.attempt_id=a.id)) AND EXISTS(
             SELECT 1 FROM snapshots v WHERE v.id=a.accepted_snapshot_id AND v.complete=1 AND v.attempt_id=a.id
               AND v.workspace_id=w.id AND v.candidate_head=o.head AND v.manifest_hash=s.candidate_hash)))
   ))
 AND NOT EXISTS(SELECT 1 FROM task_ends WHERE task_id=t.id)
 AND NOT EXISTS(SELECT 1 FROM cmux_task_workspaces WHERE task_id=t.id AND state IN ('opening','open','unknown'))
 AND NOT EXISTS(SELECT 1 FROM recovery_records WHERE attempt_id=a.id AND state='attention_required')
 AND NOT EXISTS(SELECT 1 FROM launch_permits WHERE attempt_id=a.id AND state='issued')
 AND NOT EXISTS(SELECT 1 FROM review_requests WHERE attempt_id=a.id
     AND delivery_state IN ('reserved','launching','delivered','ambiguous'))
 AND NOT EXISTS(SELECT 1 FROM freeze_intents WHERE attempt_id=a.id
     AND state IN ('reserved','capturing','recovery_required'))
 AND NOT EXISTS(SELECT 1 FROM workspace_setup_runs WHERE workspace_id=w.id AND state='preparing')
 AND NOT EXISTS(SELECT 1 FROM role_generations g WHERE g.attempt_id=a.id AND
    (g.status NOT IN ('exited','launch_failed','replaced','revoked') OR NOT EXISTS(
      SELECT 1 FROM sessions x WHERE x.role_generation_id=g.id)))
 AND NOT EXISTS(SELECT 1 FROM sessions x JOIN role_generations g ON g.id=x.role_generation_id
    WHERE g.attempt_id=a.id AND (x.desired_running!=0 OR x.status NOT IN ('exited','launch_failed')
      OR NOT json_valid(x.exit_json)
      OR coalesce(json_extract(CASE WHEN json_valid(x.exit_json) THEN x.exit_json END,'$.capture_incomplete'),0)!=0
      OR coalesce(json_extract(CASE WHEN json_valid(x.exit_json) THEN x.exit_json END,'$.descendants_remained_after_kill'),0)!=0
      OR (x.status='launch_failed' AND (x.launch_state!='failed' OR x.process_identity_json IS NOT NULL
        OR json_extract(CASE WHEN json_valid(x.exit_json) THEN x.exit_json END,'$.delivery') IS NOT 'proven_nondelivery'))
      OR (x.status='exited' AND (x.capture_error IS NOT NULL
        OR ((x.capture_state!='complete' OR x.launch_state!='finished') AND NOT (
          x.capture_state IN ('complete','capturing') AND x.launch_state IN ('started','delivery_unknown')
          AND EXISTS(SELECT 1 FROM target_interrupted_reviews closed
            WHERE closed.proposal_id=link.proposal_id AND closed.session_id=x.id AND closed.recovered=1)))
        OR json_extract(CASE WHEN json_valid(x.exit_json) THEN x.exit_json END,'$.process_group_quiescent') IS NOT 1
        OR x.recovery_anchor_json IS NULL OR x.process_identity_json IS NULL
        OR NOT EXISTS(SELECT 1 FROM session_processes sp WHERE sp.session_id=x.id)))
      OR EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=x.id AND i.state NOT IN ('exited','proven_nondelivery')
        AND NOT (i.state='delivery_unknown' AND EXISTS(SELECT 1 FROM target_interrupted_reviews closed
          WHERE closed.proposal_id=link.proposal_id AND closed.session_id=x.id
            AND closed.invocation_id=i.id AND closed.recovered=1)))))
 AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id AND
    (finished_at IS NULL OR status IN ('launch_reserved','running','launch_ambiguous','recovery_required')
     OR (launch_state!='proven_nondelivery' AND (launch_state!='finished' OR recovery_anchor_json IS NULL
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.capture_incomplete') IS NOT 0
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.descendants_remained_after_kill') IS NOT 0
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.observed_stop.members_quiet') IS NOT 1
       OR NOT EXISTS(SELECT 1 FROM check_processes cp WHERE cp.check_id=check_runs.id)))));

-- Cancellation must pass normal place readmission while the proof still
-- matches. Only then may the caller retire the held link in that transaction.
CREATE TRIGGER target_source_readmission BEFORE UPDATE OF parked_generation ON claims
WHEN OLD.parked_generation IS NOT NULL AND NEW.parked_generation IS NULL AND NEW.state='running'
 AND EXISTS(SELECT 1 FROM target_links WHERE source_task_id=OLD.task_id AND disposition!='retired')
 AND NOT EXISTS(SELECT 1 FROM target_parking_sources b
     JOIN target_link_versions v ON v.link_id=b.link_id AND v.unused
     JOIN parked_claims pc ON pc.id=OLD.id AND pc.attempt_id=b.attempt_id
     JOIN target_operations o ON o.task_id=b.task_id AND o.attempt_id=b.attempt_id
       AND o.proposal_id=b.proposal_id AND o.action='cancel_link' AND o.state='pending'
       AND o.task_version=b.live_version
     WHERE b.disposition='held' AND b.task_id=OLD.task_id AND b.attempt_id=OLD.attempt_id
       AND json_extract(o.result_json,'$.request.operation_id')=o.operation_id
       AND json_extract(o.result_json,'$.request.proposal_id')=b.proposal_id
       AND json_extract(o.result_json,'$.request.target.task_id')=b.task_id
       AND json_extract(o.result_json,'$.request.target.attempt_id')=b.attempt_id
       AND json_extract(o.result_json,'$.request.target.task_version')=b.live_version
       AND json_extract(o.result_json,'$.request.decision.action')='cancel_link'
       AND json_extract(o.result_json,'$.request.decision.link_id')=b.link_id
       AND NOT EXISTS(SELECT 1 FROM attempts WHERE id=b.attempt_id AND human_acceptance_at IS NOT NULL)
       AND NOT EXISTS(SELECT 1 FROM locally_accepted_results l WHERE l.attempt_id=b.attempt_id))
BEGIN SELECT RAISE(ABORT,'Cancel the unused replacement before resuming this task.'); END;

-- A null result means the file moves may have started. Only publication of
-- the matching workspace can close this intent.
CREATE TABLE IF NOT EXISTS target_materializations (
    link_id TEXT PRIMARY KEY NOT NULL REFERENCES target_links(link_id),
    attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    workspace_id TEXT NOT NULL UNIQUE REFERENCES workspaces(id),
    tree_oid TEXT NOT NULL CHECK(length(tree_oid)=40),
    intent_json TEXT NOT NULL CHECK(json_valid(intent_json)),
    intent_hash TEXT NOT NULL CHECK(length(intent_hash)=64),
    result_json TEXT CHECK(result_json IS NULL OR json_valid(result_json))
);
CREATE TRIGGER IF NOT EXISTS target_materialization_insert BEFORE INSERT ON target_materializations
WHEN NEW.result_json IS NOT NULL OR NOT EXISTS(
    SELECT 1 FROM target_links l JOIN workspaces w ON w.attempt_id=l.consumed_attempt_id
    WHERE l.link_id=NEW.link_id AND l.disposition='consumed'
      AND w.attempt_id=NEW.attempt_id AND w.id=NEW.workspace_id)
BEGIN SELECT RAISE(ABORT,'Review the replacement workspace.'); END;
CREATE TRIGGER IF NOT EXISTS target_materialization_finish BEFORE UPDATE ON target_materializations
WHEN OLD.result_json IS NOT NULL OR NEW.result_json IS NULL
 OR (OLD.link_id,OLD.attempt_id,OLD.workspace_id,OLD.tree_oid,OLD.intent_json,OLD.intent_hash)
 IS NOT (NEW.link_id,NEW.attempt_id,NEW.workspace_id,NEW.tree_oid,NEW.intent_json,NEW.intent_hash)
BEGIN SELECT RAISE(ABORT,'Keep the original replacement evidence.'); END;
CREATE TRIGGER IF NOT EXISTS target_materialization_keep BEFORE DELETE ON target_materializations
BEGIN SELECT RAISE(ABORT,'Keep the original replacement evidence.'); END;
CREATE TRIGGER IF NOT EXISTS state_revision_target_materializations_insert AFTER INSERT ON target_materializations
BEGIN UPDATE state_revision SET revision=revision+1; END;
DROP TRIGGER IF EXISTS state_revision_target_materializations_update;
CREATE TRIGGER state_revision_target_materializations_update AFTER UPDATE ON target_materializations
WHEN OLD.result_json IS NOT NEW.result_json
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS target_materialization_ready BEFORE UPDATE OF state ON workspaces
WHEN NEW.state='ready' AND EXISTS(SELECT 1 FROM target_links l
    WHERE l.consumed_attempt_id=NEW.attempt_id AND NOT EXISTS(
        SELECT 1 FROM target_materializations m WHERE m.link_id=l.link_id AND m.workspace_id=NEW.id
          AND m.attempt_id=NEW.attempt_id AND m.result_json IS NOT NULL))
BEGIN SELECT RAISE(ABORT,'Verify the replacement files before starting.'); END;
CREATE TRIGGER IF NOT EXISTS target_materialization_launch BEFORE INSERT ON role_generations
WHEN EXISTS(SELECT 1 FROM target_links l JOIN attempts a ON a.task_id=l.successor_task_id
    WHERE a.id=NEW.attempt_id AND l.disposition='consumed' AND NOT EXISTS(
        SELECT 1 FROM target_materializations m WHERE m.link_id=l.link_id
          AND m.attempt_id=l.consumed_attempt_id AND m.result_json IS NOT NULL))
BEGIN SELECT RAISE(ABORT,'Verify the replacement files before starting.'); END;
DROP TRIGGER IF EXISTS target_materialization_writer;
CREATE TRIGGER target_materialization_writer BEFORE INSERT ON implementation_lanes
WHEN EXISTS(SELECT 1 FROM target_links l JOIN attempts a ON a.task_id=l.successor_task_id
    WHERE a.id=NEW.attempt_id AND l.disposition='consumed')
BEGIN SELECT RAISE(ABORT,'Use the default writer for inherited changes.'); END;
