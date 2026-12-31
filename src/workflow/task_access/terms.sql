-- Preferences only. A saved row never authorizes work.
CREATE TABLE IF NOT EXISTS project_task_access_defaults (
    project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    choices_json TEXT NOT NULL CHECK(json_valid(choices_json))
);
CREATE TABLE IF NOT EXISTS task_access_choices (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    choices_json TEXT NOT NULL CHECK(json_valid(choices_json))
);

CREATE TABLE IF NOT EXISTS task_access_terms (
    grant_id TEXT PRIMARY KEY NOT NULL REFERENCES task_access_grants(id) ON DELETE CASCADE,
    terms_version INTEGER NOT NULL CHECK(terms_version=3),
    choices_json TEXT NOT NULL CHECK(json_valid(choices_json)),
    request_hash TEXT NOT NULL CHECK(length(request_hash)=64 AND request_hash NOT GLOB '*[^0-9a-f]*'),
    restore_id TEXT
);

CREATE TRIGGER IF NOT EXISTS task_access_terms_immutable BEFORE UPDATE ON task_access_terms
BEGIN SELECT RAISE(ABORT,'Task permissions are immutable.'); END;
CREATE TRIGGER IF NOT EXISTS task_access_terms_once BEFORE INSERT ON task_access_terms
WHEN EXISTS(SELECT 1 FROM task_access_terms WHERE grant_id=NEW.grant_id)
BEGIN SELECT RAISE(ABORT,'Task permissions are already recorded.'); END;

CREATE TRIGGER IF NOT EXISTS task_access_terms_insert AFTER INSERT ON task_access_terms
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS task_access_terms_delete AFTER DELETE ON task_access_terms
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- A reservation has no candidate. Only the handoff transaction can bind one
-- before task_access_end expires the execution grant.
CREATE TABLE IF NOT EXISTS task_local_acceptance (
    grant_id TEXT PRIMARY KEY NOT NULL REFERENCES task_access_terms(grant_id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    reserved_attempt TEXT NOT NULL UNIQUE,
    task_version INTEGER NOT NULL CHECK(task_version>0),
    disposition TEXT NOT NULL CHECK(disposition IN ('reserved','pending','retired')),
    snapshot_id TEXT,
    candidate_hash TEXT,
    evidence_hash TEXT CHECK(length(evidence_hash)=64 AND evidence_hash NOT GLOB '*[^0-9a-f]*'),
    CHECK(disposition='retired' OR
          (disposition='reserved' AND snapshot_id IS NULL AND candidate_hash IS NULL AND evidence_hash IS NULL) OR
          (disposition='pending' AND snapshot_id IS NOT NULL AND candidate_hash IS NOT NULL AND evidence_hash IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS task_local_acceptance_open ON task_local_acceptance(task_id)
WHERE disposition!='retired';

CREATE TRIGGER IF NOT EXISTS task_local_acceptance_once BEFORE INSERT ON task_local_acceptance
WHEN NEW.disposition!='reserved' OR EXISTS(SELECT 1 FROM task_local_acceptance
    WHERE grant_id=NEW.grant_id OR reserved_attempt=NEW.reserved_attempt)
BEGIN SELECT RAISE(ABORT,'The local decision is already recorded.'); END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_transition BEFORE UPDATE ON task_local_acceptance
WHEN (NEW.grant_id,NEW.task_id,NEW.reserved_attempt) IS NOT (OLD.grant_id,OLD.task_id,OLD.reserved_attempt)
  OR OLD.disposition='retired'
  OR (NEW.disposition!='retired' AND (OLD.disposition!='reserved' OR NEW.task_version!=OLD.task_version+1))
BEGIN SELECT RAISE(ABORT,'The local decision is no longer available.'); END;

CREATE TRIGGER IF NOT EXISTS task_local_acceptance_insert AFTER INSERT ON task_local_acceptance
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_update AFTER UPDATE ON task_local_acceptance
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_delete AFTER DELETE ON task_local_acceptance
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Each running step advances the task version, so its reservation must follow.
DROP TRIGGER IF EXISTS task_local_acceptance_task;
CREATE TRIGGER task_local_acceptance_task AFTER UPDATE ON tasks
BEGIN
    UPDATE task_local_acceptance SET task_version=NEW.version
    WHERE task_id=OLD.id AND disposition='reserved'
      AND task_version=OLD.version AND NEW.version=OLD.version+1
      AND OLD.lifecycle IN ('in_progress','validation')
      AND NEW.lifecycle IN ('in_progress','validation')
      AND EXISTS(SELECT 1 FROM task_access_grants g WHERE g.id=task_local_acceptance.grant_id
           AND g.state='active' AND g.attempt_id=task_local_acceptance.reserved_attempt);
    UPDATE task_local_acceptance SET disposition='retired'
    WHERE task_id=OLD.id AND disposition!='retired'
      AND (task_version!=NEW.version OR NEW.archived_at IS NOT NULL
           OR (OLD.project_id,OLD.title,OLD.description,OLD.acceptance_criteria_json)
              IS NOT (NEW.project_id,NEW.title,NEW.description,NEW.acceptance_criteria_json)
           OR NEW.lifecycle IN ('backlog','cancelled','done')
           OR (disposition='pending' AND (OLD.lifecycle='awaiting_review'
               OR NEW.lifecycle!='awaiting_review' OR NEW.attention!='needs_human_review')));
END;

CREATE TRIGGER IF NOT EXISTS task_local_acceptance_attempt AFTER UPDATE ON attempts
WHEN (NEW.task_id,NEW.phase,NEW.status,NEW.accepted_snapshot_id,NEW.candidate_hash,NEW.human_acceptance_at)
  IS NOT (OLD.task_id,OLD.phase,OLD.status,OLD.accepted_snapshot_id,OLD.candidate_hash,OLD.human_acceptance_at)
BEGIN
    UPDATE task_local_acceptance SET disposition='retired'
    WHERE reserved_attempt=OLD.id AND disposition='pending';
END;

CREATE TRIGGER IF NOT EXISTS task_local_acceptance_end AFTER UPDATE OF state ON task_access_grants
WHEN NEW.state IN ('revoked','expired')
BEGIN
    UPDATE task_local_acceptance SET disposition='retired'
    WHERE grant_id=NEW.id AND disposition!='retired'
      AND (NEW.state='revoked' OR disposition='reserved' OR NOT EXISTS(
          SELECT 1 FROM tasks WHERE id=NEW.task_id AND lifecycle='awaiting_review'
            AND version=task_local_acceptance.task_version AND attention='needs_human_review'));
END;

CREATE TRIGGER IF NOT EXISTS task_local_acceptance_restore AFTER INSERT ON recovery_records
WHEN NEW.id='database-restore-hold'
BEGIN UPDATE task_local_acceptance SET disposition='retired' WHERE disposition!='retired'; END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_restore_update AFTER UPDATE ON recovery_records
WHEN NEW.id='database-restore-hold' AND NEW.state='attention_required'
BEGIN UPDATE task_local_acceptance SET disposition='retired' WHERE disposition!='retired'; END;

-- The service's own decision. It never stands in for a person's acceptance.
CREATE TABLE IF NOT EXISTS task_local_acceptance_receipts (
    operation_id TEXT PRIMARY KEY NOT NULL,
    grant_id TEXT NOT NULL UNIQUE REFERENCES task_local_acceptance(grant_id) ON DELETE CASCADE,
    task_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL UNIQUE,
    snapshot_id TEXT NOT NULL,
    candidate_hash TEXT NOT NULL,
    evidence_hash TEXT NOT NULL,
    actor_kind TEXT NOT NULL CHECK(actor_kind='service'),
    reviewed_version INTEGER NOT NULL,
    accepted_version INTEGER NOT NULL CHECK(accepted_version=reviewed_version+1),
    created_at TEXT NOT NULL
);
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_receipt_once BEFORE INSERT ON task_local_acceptance_receipts
WHEN EXISTS(SELECT 1 FROM task_local_acceptance_receipts
       WHERE operation_id=NEW.operation_id OR grant_id=NEW.grant_id OR attempt_id=NEW.attempt_id)
  OR NOT EXISTS(SELECT 1 FROM task_local_acceptance l
       JOIN tasks t ON t.id=l.task_id AND t.version=l.task_version
         AND t.lifecycle='awaiting_review' AND t.attention='needs_human_review'
       JOIN attempts a ON a.id=l.reserved_attempt AND a.task_id=t.id
         AND a.phase='awaiting_human_review' AND a.status='running' AND a.human_acceptance_at IS NULL
         AND a.accepted_snapshot_id=l.snapshot_id AND a.candidate_hash=l.candidate_hash
       WHERE l.grant_id=NEW.grant_id AND l.disposition='pending'
         AND (l.task_id,l.reserved_attempt,l.task_version,l.snapshot_id,l.candidate_hash,l.evidence_hash)
           IS (NEW.task_id,NEW.attempt_id,NEW.reviewed_version,NEW.snapshot_id,NEW.candidate_hash,NEW.evidence_hash))
BEGIN SELECT RAISE(ABORT,'The local decision is no longer available.'); END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_receipt_update BEFORE UPDATE ON task_local_acceptance_receipts
BEGIN SELECT RAISE(ABORT,'The local decision is immutable.'); END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_receipt_delete BEFORE DELETE ON task_local_acceptance_receipts
WHEN EXISTS(SELECT 1 FROM tasks WHERE id=OLD.task_id)
BEGIN SELECT RAISE(ABORT,'The local decision is immutable.'); END;
CREATE TRIGGER IF NOT EXISTS task_local_acceptance_receipt_insert AFTER INSERT ON task_local_acceptance_receipts
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Readers add their own lifecycle checks. A newer attempt ends a done result's authority.
DROP VIEW IF EXISTS locally_accepted_results;
CREATE VIEW locally_accepted_results AS
SELECT r.operation_id,r.task_id,r.attempt_id
FROM task_local_acceptance_receipts r
JOIN task_local_acceptance l ON l.grant_id=r.grant_id AND l.disposition='retired'
  AND (l.task_id,l.reserved_attempt,l.task_version,l.snapshot_id,l.candidate_hash,l.evidence_hash)
    IS (r.task_id,r.attempt_id,r.reviewed_version,r.snapshot_id,r.candidate_hash,r.evidence_hash)
JOIN task_access_terms terms ON terms.grant_id=r.grant_id
JOIN task_access_grants g ON g.id=r.grant_id AND g.task_id=r.task_id
  AND g.attempt_id=r.attempt_id AND g.state='expired'
JOIN tasks t ON t.id=r.task_id AND t.version>=r.accepted_version
JOIN attempts a ON a.id=r.attempt_id AND a.task_id=r.task_id AND a.human_acceptance_at IS NULL
  AND a.accepted_snapshot_id=r.snapshot_id AND a.candidate_hash=r.candidate_hash
JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=a.id AND s.complete=1
  AND s.manifest_hash=r.candidate_hash
WHERE r.actor_kind='service'
  AND (a.status IN ('rework_staging','reworked') OR (a.status='done'
    AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.task_id=a.task_id AND n.rowid>a.rowid)))
  AND (SELECT count(*) FROM audit_events e WHERE e.operation_id=r.operation_id
    AND e.event_code='task_access.local_accepted' AND e.actor_kind='service'
    AND e.entity_kind='task' AND e.entity_id=r.task_id
    AND e.old_version=r.reviewed_version AND e.new_version=r.accepted_version
    AND json_extract(e.detail_json,'$.grant_id')=r.grant_id
    AND json_extract(e.detail_json,'$.attempt_id')=r.attempt_id
    AND json_extract(e.detail_json,'$.snapshot_id')=r.snapshot_id
    AND json_extract(e.detail_json,'$.candidate_hash')=r.candidate_hash
    AND json_extract(e.detail_json,'$.evidence_hash')=r.evidence_hash)=1;
