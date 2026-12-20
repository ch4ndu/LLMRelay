DROP TRIGGER delivery_task_archive;
DROP TRIGGER delivery_project_relink;
DROP TRIGGER delivery_claim;
DROP TRIGGER delivery_claim_resume;
DROP TRIGGER delivery_conversation;
DROP TRIGGER delivery_conversation_resume;
DROP INDEX one_pending_checkout_delivery;
DROP TRIGGER preserve_workspace_reservation;
DROP TRIGGER primary_workspace_admission;
DROP TRIGGER separate_workspace_admission;
DROP TRIGGER state_revision_task_workflow_selections_update;
DROP TRIGGER state_revision_claims_update;
DROP INDEX one_primary_claim_per_repository;
DROP INDEX one_claim_per_separate_workspace;
ALTER TABLE claims DROP COLUMN separate_workspace;
ALTER TABLE task_workflow_selections DROP COLUMN allow_parallel;
CREATE UNIQUE INDEX one_active_claim_per_repository ON claims(repository_identity)
    WHERE state IN ('reserved','launching','running','unknown','stopping');
CREATE TRIGGER state_revision_task_workflow_selections_update AFTER UPDATE ON task_workflow_selections
WHEN (OLD.task_id,OLD.family,OLD.definition_id,OLD.execution_config_revision_id,OLD.profile_revision_id,OLD.check_ids_json,OLD.selection_revision,OLD.selection_hash,OLD.admission_state,OLD.admitted_task_version,OLD.admission_reason,OLD.created_at,OLD.updated_at,OLD.workspace_mode,OLD.preset,OLD.reviewer_profile_revision_id)
IS NOT (NEW.task_id,NEW.family,NEW.definition_id,NEW.execution_config_revision_id,NEW.profile_revision_id,NEW.check_ids_json,NEW.selection_revision,NEW.selection_hash,NEW.admission_state,NEW.admitted_task_version,NEW.admission_reason,NEW.created_at,NEW.updated_at,NEW.workspace_mode,NEW.preset,NEW.reviewer_profile_revision_id)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_claims_update AFTER UPDATE ON claims
WHEN OLD.id IS NOT NEW.id OR OLD.task_id IS NOT NEW.task_id
  OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.repository_identity IS NOT NEW.repository_identity OR OLD.state IS NOT NEW.state
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;
PRAGMA user_version=54;
