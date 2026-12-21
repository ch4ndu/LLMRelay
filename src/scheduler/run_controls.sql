CREATE TABLE IF NOT EXISTS project_run_controls (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    started_at TEXT,
    paused INTEGER NOT NULL CHECK(paused IN (0,1)),
    start_limit INTEGER NOT NULL CHECK(start_limit BETWEEN 1 AND 100),
    failure_limit INTEGER NOT NULL CHECK(failure_limit BETWEEN 1 AND 20),
    concurrency_limit INTEGER NOT NULL CHECK(concurrency_limit BETWEEN 1 AND 2),
    hold_checks INTEGER NOT NULL CHECK(hold_checks IN (0,1)),
    consecutive_failures INTEGER NOT NULL DEFAULT 0
);

-- Keep only the current budget. Resetting it also detaches pending outcomes
-- from the previous run, even if an old check finishes after a restart.
CREATE TABLE IF NOT EXISTS automatic_task_starts (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    project_id TEXT NOT NULL REFERENCES project_run_controls(project_id) ON DELETE CASCADE,
    outcome TEXT CHECK(outcome IN ('failure','review'))
);
CREATE INDEX IF NOT EXISTS automatic_task_starts_project ON automatic_task_starts(project_id);

-- Both the settings and their live counts are part of the board snapshot.
CREATE TRIGGER IF NOT EXISTS state_revision_project_run_controls_insert AFTER INSERT ON project_run_controls
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_project_run_controls_delete AFTER DELETE ON project_run_controls
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_project_run_controls_update AFTER UPDATE ON project_run_controls
WHEN OLD.project_id IS NOT NEW.project_id OR OLD.started_at IS NOT NEW.started_at
  OR OLD.paused IS NOT NEW.paused OR OLD.start_limit IS NOT NEW.start_limit
  OR OLD.failure_limit IS NOT NEW.failure_limit OR OLD.concurrency_limit IS NOT NEW.concurrency_limit
  OR OLD.hold_checks IS NOT NEW.hold_checks OR OLD.consecutive_failures IS NOT NEW.consecutive_failures
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER IF NOT EXISTS state_revision_automatic_task_starts_insert AFTER INSERT ON automatic_task_starts
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_automatic_task_starts_delete AFTER DELETE ON automatic_task_starts
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER IF NOT EXISTS state_revision_automatic_task_starts_update AFTER UPDATE ON automatic_task_starts
WHEN OLD.attempt_id IS NOT NEW.attempt_id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.outcome IS NOT NEW.outcome
BEGIN UPDATE state_revision SET revision = revision + 1; END;

-- Each attempt contributes its first outcome once, in completion order.
-- A different task reaching review cannot reopen a tripped failure limit.
CREATE TRIGGER IF NOT EXISTS run_control_outcome AFTER UPDATE OF outcome ON automatic_task_starts
WHEN OLD.outcome IS NULL AND NEW.outcome IS NOT NULL
BEGIN
    UPDATE project_run_controls
       SET consecutive_failures=CASE WHEN NEW.outcome='failure' THEN consecutive_failures+1 ELSE 0 END
     WHERE project_id=NEW.project_id AND (NEW.outcome='failure' OR consecutive_failures<failure_limit);
END;

-- A profile probe also enters awaiting_human before its evidence is checked.
-- Only a successful settlement moves that probe to done.
CREATE TRIGGER IF NOT EXISTS run_control_attempt_outcome AFTER UPDATE OF status,phase ON attempts
WHEN NEW.status IN ('failed','needs_recovery','done') OR NEW.phase='awaiting_human_review'
  OR (NEW.phase='awaiting_human' AND NOT EXISTS (
      SELECT 1 FROM workflow_run_profiles rp JOIN profile_admissions p ON p.id=rp.admission_id
       WHERE rp.attempt_id=NEW.id AND p.probe_task_id=NEW.task_id))
BEGIN
    UPDATE automatic_task_starts
       SET outcome=CASE WHEN NEW.status IN ('failed','needs_recovery') THEN 'failure' ELSE 'review' END
     WHERE attempt_id=NEW.id AND outcome IS NULL;
END;

CREATE TRIGGER IF NOT EXISTS run_control_agent_launch AFTER UPDATE OF status ON role_generations
WHEN NEW.status='launch_failed'
BEGIN
    UPDATE automatic_task_starts SET outcome='failure' WHERE attempt_id=NEW.attempt_id AND outcome IS NULL;
END;

-- A writer can exit before its first hook. A requested stop or a report
-- from this invocation leaves the outcome to its normal workflow owner.
CREATE TRIGGER IF NOT EXISTS run_control_agent_exit AFTER UPDATE OF status ON sessions
WHEN OLD.status IN ('running','interrupt_requested','recovery_required') AND NEW.status='exited'
  AND NEW.role_generation_id IS NOT NULL AND json_valid(NEW.exit_json)
  AND json_type(NEW.exit_json,'$.success')='false'
  AND json_type(NEW.exit_json,'$.process_group_quiescent')='true'
  AND json_type(NEW.exit_json,'$.app_stop_requested')='false'
BEGIN
    UPDATE automatic_task_starts SET outcome='failure'
     WHERE attempt_id=(SELECT attempt_id FROM role_generations WHERE id=NEW.role_generation_id)
       AND outcome IS NULL AND NOT EXISTS (
           SELECT 1 FROM role_results r WHERE r.session_id=NEW.id AND r.role_generation_id=NEW.role_generation_id
             AND r.created_at>=COALESCE((SELECT created_at FROM resume_invocations
                WHERE session_id=NEW.id AND transcript_epoch=NEW.transcript_epoch),NEW.created_at));
END;

CREATE TRIGGER IF NOT EXISTS run_control_provider AFTER INSERT ON provider_failure_holds
WHEN NEW.state='active'
BEGIN
    UPDATE automatic_task_starts SET outcome='failure' WHERE attempt_id=NEW.attempt_id AND outcome IS NULL;
END;

CREATE TRIGGER IF NOT EXISTS run_control_check AFTER UPDATE OF status ON check_runs
WHEN NEW.status IN ('launch_failed','launch_ambiguous','precondition_failed','recovery_required')
  OR (NEW.status='finished' AND NEW.exit_code IS NOT 0
      AND json_valid(NEW.evidence_json)
      AND json_extract(NEW.evidence_json,'$.task_access_stop_reason') IS NULL
      AND json_extract(NEW.evidence_json,'$.schedule_stop_reason') IS NULL)
BEGIN
    UPDATE automatic_task_starts SET outcome='failure' WHERE attempt_id=NEW.attempt_id AND outcome IS NULL;
END;

CREATE TRIGGER IF NOT EXISTS run_control_coordinator AFTER INSERT ON recovery_records
WHEN NEW.state='attention_required' AND json_valid(NEW.detail_json)
  AND json_extract(NEW.detail_json,'$.kind')='coordinator_failure'
BEGIN
    UPDATE automatic_task_starts SET outcome='failure' WHERE attempt_id=NEW.attempt_id AND outcome IS NULL;
END;
