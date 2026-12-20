-- The assessment remains the public citation. Optional observations never enter search.
CREATE TABLE lesson_proposals (
    project_id TEXT NOT NULL,
    entry_id TEXT PRIMARY KEY NOT NULL,
    result_id TEXT NOT NULL UNIQUE,
    version INTEGER NOT NULL CHECK(version=1),
    observation TEXT NOT NULL CHECK(length(CAST(observation AS BLOB)) BETWEEN 1 AND 240),
    path TEXT NOT NULL,
    content_key TEXT NOT NULL,
    check_id TEXT NOT NULL,
    selected_revision INTEGER NOT NULL,
    transcript_epoch TEXT NOT NULL,
    UNIQUE(project_id,entry_id),
    FOREIGN KEY(project_id,entry_id) REFERENCES project_ledger(project_id,id)
);
CREATE INDEX lesson_duplicates ON lesson_proposals(project_id,content_key);
CREATE TRIGGER lesson_proposal_immutable BEFORE UPDATE ON lesson_proposals
BEGIN SELECT RAISE(ABORT,'Immutable lesson proposal'); END;

CREATE TABLE lesson_suppressions (
    project_id TEXT NOT NULL,
    content_key TEXT NOT NULL,
    correction_id TEXT NOT NULL,
    PRIMARY KEY(project_id,content_key),
    FOREIGN KEY(project_id,correction_id) REFERENCES project_ledger(project_id,id)
);

-- A null proof pins the accepted source for bounded deferred file verification.
CREATE TABLE lesson_evidence (
    project_id TEXT NOT NULL,
    entry_id TEXT PRIMARY KEY NOT NULL,
    snapshot_id TEXT NOT NULL,
    candidate_hash TEXT NOT NULL,
    run_id TEXT NOT NULL,
    binding_id TEXT NOT NULL,
    freeze_id TEXT,
    file_json TEXT CHECK(file_json IS NULL OR json_valid(file_json)),
    accepted_at TEXT NOT NULL,
    FOREIGN KEY(project_id,entry_id) REFERENCES lesson_proposals(project_id,entry_id)
);
CREATE INDEX lesson_recent ON lesson_evidence(project_id,accepted_at DESC,entry_id);
CREATE TRIGGER lesson_evidence_immutable BEFORE UPDATE ON lesson_evidence
BEGIN SELECT RAISE(ABORT,'Immutable lesson evidence'); END;

CREATE TABLE lesson_selections (
    attempt_id TEXT PRIMARY KEY NOT NULL REFERENCES attempts(id),
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    memory_revision TEXT NOT NULL,
    references_json TEXT NOT NULL CHECK(json_valid(references_json) AND json_type(references_json)='array'
        AND json_array_length(references_json)<=3)
);
CREATE TRIGGER lesson_selection_immutable BEFORE UPDATE ON lesson_selections
BEGIN SELECT RAISE(ABORT,'Immutable lesson selection'); END;

CREATE TABLE lesson_receipts (
    id TEXT PRIMARY KEY NOT NULL,
    request_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    attempt_id TEXT NOT NULL REFERENCES lesson_selections(attempt_id),
    role_generation_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    transcript_epoch TEXT NOT NULL,
    role TEXT NOT NULL,
    provider TEXT NOT NULL,
    references_json TEXT NOT NULL CHECK(json_valid(references_json) AND json_type(references_json)='array'
        AND json_array_length(references_json) BETWEEN 1 AND 3),
    projection_revision TEXT NOT NULL,
    response_digest TEXT NOT NULL,
    reserved_at TEXT NOT NULL,
    served_at TEXT
);
