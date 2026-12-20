CREATE TABLE project_memory (
    project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0
);
CREATE TRIGGER project_memory_insert AFTER INSERT ON project_memory
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;
CREATE TRIGGER project_memory_update AFTER UPDATE ON project_memory
WHEN OLD.revision IS NOT NEW.revision OR OLD.enabled IS NOT NEW.enabled
    OR OLD.generation IS NOT NEW.generation
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TABLE memory_operations (
    operation_id TEXT PRIMARY KEY COLLATE NOCASE NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id),
    command_json TEXT NOT NULL,
    result_json TEXT NOT NULL
);
CREATE TABLE lesson_withdrawals (
    project_id TEXT NOT NULL,
    content_key TEXT NOT NULL,
    operation_id TEXT NOT NULL REFERENCES memory_operations(operation_id),
    PRIMARY KEY(project_id,content_key)
);
CREATE VIEW withdrawn_lessons AS
SELECT p.project_id,p.entry_id FROM lesson_proposals p
WHERE EXISTS(SELECT 1 FROM lesson_withdrawals w WHERE w.project_id=p.project_id AND w.content_key=p.content_key)
   OR EXISTS(SELECT 1 FROM lesson_suppressions s WHERE s.project_id=p.project_id AND s.content_key=p.content_key);

ALTER TABLE lesson_selections ADD COLUMN generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE lesson_receipts ADD COLUMN reasons_json TEXT CHECK(reasons_json IS NULL OR
    (json_valid(reasons_json) AND json_array_length(reasons_json)=json_array_length(references_json)));
CREATE INDEX lesson_by_task ON lesson_receipts(project_id,task_id,reserved_at DESC,id DESC);

CREATE TABLE lesson_proofs (
    project_id TEXT NOT NULL,
    entry_id TEXT PRIMARY KEY NOT NULL REFERENCES lesson_evidence(entry_id),
    snapshot_id TEXT NOT NULL,
    candidate_hash TEXT NOT NULL,
    run_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    file_json TEXT NOT NULL CHECK(json_valid(file_json)),
    FOREIGN KEY(project_id,entry_id) REFERENCES lesson_proposals(project_id,entry_id)
);
CREATE TRIGGER lesson_proof_immutable BEFORE UPDATE ON lesson_proofs
BEGIN SELECT RAISE(ABORT,'Immutable lesson proof'); END;
CREATE TRIGGER lesson_proof_retained BEFORE DELETE ON lesson_proofs
BEGIN SELECT RAISE(ABORT,'Immutable lesson proof'); END;
