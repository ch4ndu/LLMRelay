-- Existing selections and every existing claim retain exclusive ownership.
ALTER TABLE task_workflow_selections ADD COLUMN allow_parallel INTEGER NOT NULL DEFAULT 0
    CHECK (allow_parallel IN (0,1) AND (allow_parallel=0 OR workspace_mode='isolated_worktree'));
ALTER TABLE claims ADD COLUMN separate_workspace TEXT REFERENCES workspaces(id);

-- Invalidate a projection once even when multiple columns change together.
DROP TRIGGER state_revision_task_workflow_selections_update;
CREATE TRIGGER state_revision_task_workflow_selections_update AFTER UPDATE ON task_workflow_selections
WHEN (OLD.task_id,OLD.family,OLD.definition_id,OLD.execution_config_revision_id,
       OLD.profile_revision_id,OLD.check_ids_json,OLD.selection_revision,OLD.selection_hash,
       OLD.admission_state,OLD.admitted_task_version,OLD.admission_reason,OLD.created_at,
       OLD.updated_at,OLD.workspace_mode,OLD.preset,OLD.reviewer_profile_revision_id,
       OLD.allow_parallel)
IS NOT (NEW.task_id,NEW.family,NEW.definition_id,NEW.execution_config_revision_id,
       NEW.profile_revision_id,NEW.check_ids_json,NEW.selection_revision,NEW.selection_hash,
       NEW.admission_state,NEW.admitted_task_version,NEW.admission_reason,NEW.created_at,
       NEW.updated_at,NEW.workspace_mode,NEW.preset,NEW.reviewer_profile_revision_id,
       NEW.allow_parallel)
BEGIN UPDATE state_revision SET revision=revision+1; END;
DROP TRIGGER state_revision_claims_update;
CREATE TRIGGER state_revision_claims_update AFTER UPDATE ON claims
WHEN (OLD.id,OLD.task_id,OLD.attempt_id,OLD.repository_identity,
       OLD.state,OLD.process_identity_json,OLD.created_at,OLD.updated_at,
       OLD.separate_workspace)
IS NOT (NEW.id,NEW.task_id,NEW.attempt_id,NEW.repository_identity,
       NEW.state,NEW.process_identity_json,NEW.created_at,NEW.updated_at,
       NEW.separate_workspace)
BEGIN UPDATE state_revision SET revision=revision+1; END;

DROP INDEX one_active_claim_per_repository;
CREATE UNIQUE INDEX one_primary_claim_per_repository ON claims(repository_identity)
WHERE separate_workspace IS NULL AND state IN ('reserved','launching','running','unknown','stopping');
CREATE UNIQUE INDEX one_claim_per_separate_workspace ON claims(separate_workspace)
WHERE separate_workspace IS NOT NULL AND state IN ('reserved','launching','running','unknown','stopping');

-- The scheduler creates the workspace and claim together in its IMMEDIATE transaction.
-- Only a new, explicitly selected detached checkout may take the additional slot.
CREATE TRIGGER separate_workspace_admission BEFORE INSERT ON claims
WHEN NEW.separate_workspace IS NOT NULL
BEGIN
    SELECT RAISE(ABORT,'invalid separate workspace reservation') WHERE
        NEW.state!='reserved' OR NOT EXISTS (
            SELECT 1 FROM workspaces w
            JOIN attempts a ON a.id=w.attempt_id
            JOIN tasks t ON t.id=a.task_id
            JOIN projects p ON p.id=t.project_id
            JOIN task_workflow_selections s ON s.task_id=t.id
            WHERE w.id=NEW.separate_workspace AND w.attempt_id=NEW.attempt_id
              AND t.id=NEW.task_id AND p.repository_identity=NEW.repository_identity
              AND w.repository_identity=NEW.repository_identity AND w.state='reserved'
              AND s.allow_parallel=1 AND s.workspace_mode='isolated_worktree'
              AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
              AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
              AND w.path!=p.repository_path AND w.base_revision=a.base_revision
              AND w.worktree_head=w.base_revision
              AND NOT EXISTS (
                SELECT 1 FROM claims c LEFT JOIN workspaces other ON other.attempt_id=c.attempt_id
                WHERE c.state IN ('reserved','launching','running','unknown','stopping')
                  AND (c.task_id=t.id OR other.path=w.path OR
                    (c.repository_identity=p.repository_identity AND
                     (c.state!='running' OR other.state IS NOT 'ready'
                      OR other.repository_identity IS NOT p.repository_identity)))
              )
        );
END;
CREATE TRIGGER primary_workspace_admission BEFORE INSERT ON claims
WHEN NEW.separate_workspace IS NULL AND NEW.state IN ('reserved','launching','running','unknown','stopping')
AND EXISTS (SELECT 1 FROM claims WHERE repository_identity=NEW.repository_identity
            AND separate_workspace IS NOT NULL AND state IN ('reserved','launching','running','unknown','stopping'))
BEGIN SELECT RAISE(ABORT,'a separate workspace is still active'); END;
CREATE TRIGGER preserve_workspace_reservation BEFORE UPDATE OF separate_workspace,repository_identity,attempt_id,task_id,state ON claims
WHEN ((NEW.separate_workspace IS NOT NULL OR OLD.separate_workspace IS NOT NULL)
      AND (NEW.repository_identity!=OLD.repository_identity OR NEW.task_id!=OLD.task_id
           OR ((NEW.attempt_id!=OLD.attempt_id OR NEW.separate_workspace IS NOT OLD.separate_workspace)
               AND NOT EXISTS (
                 -- Rework transfers the running claim only when publishing its exact child.
                 SELECT 1 FROM rework_intents ri JOIN attempts a ON a.id=ri.new_attempt_id
                 JOIN workspaces w ON w.attempt_id=a.id
                 JOIN workspaces parent ON parent.attempt_id=ri.parent_attempt_id
                 JOIN snapshots source ON source.id=ri.snapshot_id AND source.attempt_id=parent.attempt_id
                 WHERE OLD.state='running' AND NEW.state='running' AND ri.state='materializing'
                   AND ri.parent_attempt_id=OLD.attempt_id AND ri.new_attempt_id=NEW.attempt_id
                   AND a.task_id=OLD.task_id AND a.status='materialization_pending'
                   AND parent.id=OLD.separate_workspace AND w.id=NEW.separate_workspace
                   AND w.repository_identity=OLD.repository_identity AND w.state='ready'
                   AND w.path!=parent.path AND source.complete=1 AND w.base_revision=source.snapshot_base
                   AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
                   AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
                   AND NOT EXISTS (SELECT 1 FROM claims c JOIN workspaces other ON other.attempt_id=c.attempt_id
                                   WHERE other.path=w.path AND c.state IN ('reserved','launching','running','unknown','stopping'))
               ))))
  OR (OLD.state NOT IN ('reserved','launching','running','unknown','stopping')
      AND NEW.state IN ('reserved','launching','running','unknown','stopping')
      AND (NEW.separate_workspace IS NOT NULL OR EXISTS (
          SELECT 1 FROM claims WHERE repository_identity=NEW.repository_identity
          AND separate_workspace IS NOT NULL AND state IN ('reserved','launching','running','unknown','stopping'))))
BEGIN SELECT RAISE(ABORT,'workspace reservations cannot be reassigned'); END;

-- Apply and Undo publish an intent before moving files. Keep the repository
-- reserved across a service restart until the exact operation is reconciled.
CREATE UNIQUE INDEX one_pending_checkout_delivery ON operation_receipts(actor_key)
WHERE operation_kind='taskdeck_delivery_pending';
CREATE TRIGGER delivery_claim BEFORE INSERT ON claims
WHEN NEW.state IN ('reserved','launching','running','unknown','stopping')
 AND EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=NEW.repository_identity AND operation_kind='taskdeck_delivery_pending')
BEGIN SELECT RAISE(ABORT,'finish applying or undoing the saved result first'); END;
CREATE TRIGGER delivery_claim_resume BEFORE UPDATE OF state,repository_identity ON claims
WHEN NEW.state IN ('reserved','launching','running','unknown','stopping')
 AND EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=NEW.repository_identity AND operation_kind='taskdeck_delivery_pending')
BEGIN SELECT RAISE(ABORT,'finish applying or undoing the saved result first'); END;
CREATE TRIGGER delivery_conversation BEFORE INSERT ON conversation_reservations
WHEN NEW.state!='released'
 AND EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=NEW.repository_identity AND operation_kind='taskdeck_delivery_pending')
BEGIN SELECT RAISE(ABORT,'finish applying or undoing the saved result first'); END;
CREATE TRIGGER delivery_conversation_resume BEFORE UPDATE OF state,repository_identity ON conversation_reservations
WHEN NEW.state!='released'
 AND EXISTS(SELECT 1 FROM operation_receipts WHERE actor_key=NEW.repository_identity AND operation_kind='taskdeck_delivery_pending')
BEGIN SELECT RAISE(ABORT,'finish applying or undoing the saved result first'); END;

-- Keep the recovery surface reachable until delivery completes or is released.
CREATE TRIGGER delivery_task_archive BEFORE UPDATE OF archived_at ON tasks
WHEN NEW.archived_at IS NOT NULL AND EXISTS (
    SELECT 1 FROM operation_receipts WHERE operation_kind='taskdeck_delivery_pending'
    AND json_extract(result_json,'$.target.task_id')=OLD.id)
BEGIN SELECT RAISE(ABORT,'finish applying or undoing this result before archiving'); END;
CREATE TRIGGER delivery_project_relink BEFORE UPDATE OF repository_path,repository_identity ON projects
WHEN (NEW.repository_path IS NOT OLD.repository_path OR NEW.repository_identity IS NOT OLD.repository_identity)
 AND EXISTS (SELECT 1 FROM operation_receipts WHERE operation_kind='taskdeck_delivery_pending'
    AND json_extract(result_json,'$.target.project_id')=OLD.id)
BEGIN SELECT RAISE(ABORT,'finish applying or undoing this result before relinking'); END;
