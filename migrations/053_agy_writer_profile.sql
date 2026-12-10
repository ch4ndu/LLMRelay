-- Keep existing profile IDs, admissions and the committed state revision.
CREATE TEMP TABLE saved_profile_revisions AS SELECT id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at,purpose FROM agent_profile_revisions;
DROP TABLE agent_profile_revisions;
CREATE TABLE agent_profile_revisions (
    id TEXT PRIMARY KEY,
    profile_id TEXT NOT NULL REFERENCES agent_profiles(id),
    revision INTEGER NOT NULL CHECK(revision > 0),
    provider TEXT NOT NULL CHECK(provider IN ('codex','claude','agy')),
    adapter_id TEXT NOT NULL,
    adapter_hash TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    instructions_text TEXT NOT NULL,
    instructions_hash TEXT NOT NULL,
    policy_id TEXT NOT NULL,
    policy_revision INTEGER NOT NULL CHECK(policy_revision > 0),
    policy_hash TEXT NOT NULL,
    authority TEXT NOT NULL CHECK(authority IN ('workspace_write','read_only')),
    session_contract TEXT NOT NULL CHECK(session_contract IN ('retained','fresh')),
    profile_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    purpose TEXT NOT NULL DEFAULT 'workspace_writer' CHECK(purpose IN ('workspace_writer','repository_reader','repository_reviewer')),
    CHECK(provider != 'agy' OR purpose = 'workspace_writer'),
    UNIQUE(profile_id, revision)
);
INSERT INTO agent_profile_revisions (id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at,purpose)
SELECT id,profile_id,revision,provider,adapter_id,adapter_hash,model,effort,instructions_text,instructions_hash,policy_id,policy_revision,policy_hash,authority,session_contract,profile_hash,created_at,purpose FROM saved_profile_revisions;
DROP TABLE saved_profile_revisions;

CREATE TRIGGER state_revision_agent_profile_revisions_insert AFTER INSERT ON agent_profile_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_agent_profile_revisions_update AFTER UPDATE ON agent_profile_revisions
WHEN (OLD.id,OLD.profile_id,OLD.revision,OLD.provider,OLD.adapter_id,OLD.adapter_hash,OLD.model,OLD.effort,OLD.instructions_text,OLD.instructions_hash,OLD.policy_id,OLD.policy_revision,OLD.policy_hash,OLD.authority,OLD.session_contract,OLD.profile_hash,OLD.created_at,OLD.purpose)
IS NOT (NEW.id,NEW.profile_id,NEW.revision,NEW.provider,NEW.adapter_id,NEW.adapter_hash,NEW.model,NEW.effort,NEW.instructions_text,NEW.instructions_hash,NEW.policy_id,NEW.policy_revision,NEW.policy_hash,NEW.authority,NEW.session_contract,NEW.profile_hash,NEW.created_at,NEW.purpose)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_agent_profile_revisions_delete AFTER DELETE ON agent_profile_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;
