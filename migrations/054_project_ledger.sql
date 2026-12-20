-- The index keeps references, never copies of provider content. Removing a
-- source therefore leaves only a tombstone. Corrections are user-authored.
CREATE TABLE project_ledger (
    project_id TEXT NOT NULL,
    sequence INTEGER NOT NULL CHECK(sequence>0),
    id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    kind TEXT NOT NULL CHECK(kind IN ('assessment','decision','check','knowledge','correction')),
    source_id TEXT NOT NULL,
    task_id TEXT,
    attempt_id TEXT,
    created_at TEXT NOT NULL,
    correction TEXT,
    supersedes TEXT,
    PRIMARY KEY(project_id,sequence),
    UNIQUE(project_id,id),
    UNIQUE(kind,source_id),
    FOREIGN KEY(project_id,supersedes) REFERENCES project_ledger(project_id,id),
    CHECK((kind='correction')=(correction IS NOT NULL AND supersedes IS NOT NULL))
);
CREATE INDEX ledger_task ON project_ledger(project_id,task_id,sequence);
CREATE UNIQUE INDEX ledger_corrected ON project_ledger(project_id,supersedes) WHERE supersedes IS NOT NULL;
CREATE TRIGGER ledger_no_update BEFORE UPDATE ON project_ledger
BEGIN SELECT RAISE(ABORT,'Ledger history is immutable'); END;
CREATE TRIGGER ledger_no_delete BEFORE DELETE ON project_ledger
BEGIN SELECT RAISE(ABORT,'Ledger history is immutable'); END;

WITH sources(project_id,kind,source_id,task_id,attempt_id,created_at) AS (
    SELECT t.project_id,'assessment',r.id,t.id,a.id,r.created_at
    FROM role_results r JOIN role_generations g ON g.id=r.role_generation_id
    JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
    WHERE a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation'
    UNION ALL
    SELECT t.project_id,'check',c.id,t.id,a.id,c.created_at
    FROM check_runs c JOIN attempts a ON a.id=c.attempt_id JOIN tasks t ON t.id=a.task_id
    WHERE a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation'
    UNION ALL
    SELECT t.project_id,'decision',e.id,t.id,NULL,e.created_at
    FROM audit_events e JOIN tasks t ON t.id=e.entity_id
    WHERE e.entity_kind='task' AND e.actor_kind='human' AND e.event_code='human.command.applied' AND t.lifecycle!='validation'
    UNION ALL
    SELECT k.project_id,'knowledge',e.id,NULL,NULL,e.created_at
    FROM knowledge_events e JOIN knowledge_entries k ON k.id=e.entry_id WHERE e.kind='approved'
)
INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,attempt_id,created_at)
SELECT project_id,row_number() OVER (PARTITION BY project_id ORDER BY created_at,kind,source_id),
       kind,source_id,task_id,attempt_id,created_at FROM sources;

-- Registration shares each source's transaction. A rollback leaves no ledger entry.
CREATE TRIGGER ledger_assessment AFTER INSERT ON role_results BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,attempt_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'assessment',NEW.id,t.id,a.id,NEW.created_at
    FROM role_generations g JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
    WHERE g.id=NEW.role_generation_id AND a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation';
END;
CREATE TRIGGER ledger_check AFTER INSERT ON check_runs BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,attempt_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'check',NEW.id,t.id,a.id,NEW.created_at
    FROM attempts a JOIN tasks t ON t.id=a.task_id
    WHERE a.id=NEW.attempt_id AND a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation';
END;
CREATE TRIGGER ledger_decision AFTER INSERT ON audit_events
WHEN NEW.entity_kind='task' AND NEW.actor_kind='human' AND NEW.event_code='human.command.applied' BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'decision',NEW.id,t.id,NEW.created_at
    FROM tasks t WHERE t.id=NEW.entity_id AND t.lifecycle!='validation';
END;
CREATE TRIGGER ledger_knowledge AFTER INSERT ON knowledge_events WHEN NEW.kind='approved' BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,created_at)
    SELECT k.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=k.project_id),
           'knowledge',NEW.id,NEW.created_at
    FROM knowledge_entries k WHERE k.id=NEW.entry_id;
END;
