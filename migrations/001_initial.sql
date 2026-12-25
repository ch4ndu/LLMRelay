-- AgentPane database schema 6. The service creates it in a single transaction.

-- Projects, tasks and workspaces

CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    repository_path TEXT NOT NULL,
    repository_identity TEXT NOT NULL UNIQUE,
    base_revision TEXT NOT NULL,
    queue_paused INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    settings_json TEXT NOT NULL DEFAULT '{}',
    internal_purpose TEXT
);

CREATE TABLE tasks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
    priority INTEGER NOT NULL DEFAULT 0,
    manual_order INTEGER NOT NULL DEFAULT 0,
    lifecycle TEXT NOT NULL,
    attention TEXT NOT NULL DEFAULT 'none',
    version INTEGER NOT NULL DEFAULT 1,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    role_overrides_json TEXT NOT NULL DEFAULT '{}',
    ready_at TEXT,
    legacy_json TEXT NOT NULL DEFAULT '{}',
    knowledge_selection_json TEXT CHECK(knowledge_selection_json IS NULL OR json_valid(knowledge_selection_json)),
    knowledge_preparation_json TEXT CHECK(knowledge_preparation_json IS NULL OR json_valid(knowledge_preparation_json))
);
CREATE INDEX tasks_project_schedule ON tasks(project_id, lifecycle, priority DESC, manual_order, created_at);
CREATE INDEX tasks_project_history ON tasks(project_id,id);

CREATE TABLE task_dependencies (
    task_id TEXT NOT NULL REFERENCES tasks(id),
    depends_on_task_id TEXT NOT NULL REFERENCES tasks(id),
    integration_ref TEXT,
    integration_commit TEXT,
    verified_at TEXT,
    created_at TEXT NOT NULL,
    integration_manifest_hash TEXT,
    verification_json TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY(task_id, depends_on_task_id),
    CHECK(task_id != depends_on_task_id)
);

CREATE TABLE task_comments (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    body TEXT NOT NULL,
    actor_kind TEXT NOT NULL CHECK(actor_kind='human'),
    created_at TEXT NOT NULL
);
CREATE INDEX task_comments_task ON task_comments(task_id,created_at,id);

CREATE TABLE attempts (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    context_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    base_revision TEXT NOT NULL,
    configuration_revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    parent_attempt_id TEXT REFERENCES attempts(id),
    plan_hash TEXT,
    plan_approved_at TEXT,
    candidate_hash TEXT,
    accepted_snapshot_id TEXT,
    scope_hash TEXT,
    configuration_hash TEXT,
    step_budget INTEGER NOT NULL DEFAULT -1,
    last_coordinator_at TEXT,
    workflow_version TEXT NOT NULL DEFAULT 'trip-v1',
    workflow_hash TEXT NOT NULL DEFAULT '',
    setup_operation_id TEXT,
    upstream_source_hash TEXT,
    overlay_hash TEXT,
    structured_plan_id TEXT,
    final_repair_round INTEGER NOT NULL DEFAULT 0,
    legacy_migration_required INTEGER NOT NULL DEFAULT 1,
    manager_conformance_revision INTEGER NOT NULL DEFAULT 0,
    selected_checks_revision INTEGER NOT NULL DEFAULT 0,
    human_acceptance_at TEXT
);
CREATE INDEX attempts_task_history ON attempts(task_id,created_at,id);

CREATE TABLE claims (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    repository_identity TEXT NOT NULL,
    state TEXT NOT NULL,
    process_identity_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    separate_workspace TEXT REFERENCES workspaces(id),
    parked_generation TEXT
);
CREATE INDEX one_primary_claim_per_repository ON claims(repository_identity)
WHERE separate_workspace IS NULL AND state IN ('reserved','launching','running','unknown','stopping');
CREATE UNIQUE INDEX one_claim_per_separate_workspace ON claims(separate_workspace)
WHERE separate_workspace IS NOT NULL AND state IN ('reserved','launching','running','unknown','stopping');

CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    repository_identity TEXT NOT NULL,
    path TEXT NOT NULL,
    base_revision TEXT NOT NULL,
    worktree_head TEXT NOT NULL,
    policy_json TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE delivery_workspaces (
    workspace_id TEXT PRIMARY KEY REFERENCES workspaces(id),
    generation TEXT NOT NULL
);

CREATE TABLE task_branch_owners (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    workspace_id TEXT NOT NULL UNIQUE REFERENCES workspaces(id),
    parent TEXT REFERENCES task_branch_owners(attempt_id),
    branch TEXT NOT NULL,
    head TEXT NOT NULL,
    generation TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK(state IN ('reserved','owned','retained'))
);
CREATE UNIQUE INDEX one_task_branch_owner ON task_branch_owners(branch) WHERE state='owned';
CREATE UNIQUE INDEX one_task_branch_reservation ON task_branch_owners(branch) WHERE state='reserved';
CREATE TRIGGER task_branch_transfer BEFORE UPDATE OF attempt_id,separate_workspace ON claims
WHEN NEW.attempt_id<>OLD.attempt_id AND EXISTS (
    SELECT 1 FROM task_branch_owners WHERE attempt_id=OLD.attempt_id
) AND NOT EXISTS (
    SELECT 1 FROM task_branch_owners parent JOIN task_branch_owners child ON child.parent=parent.attempt_id
    JOIN rework_workspace_bindings b ON b.new_attempt_id=child.attempt_id AND b.parent_attempt_id=parent.attempt_id
    WHERE parent.attempt_id=OLD.attempt_id AND child.attempt_id=NEW.attempt_id
      AND parent.task_id=OLD.task_id AND child.task_id=NEW.task_id AND OLD.task_id=NEW.task_id
      AND b.claim_id=OLD.id AND OLD.id=NEW.id AND b.intent_state='materializing'
      AND parent.workspace_id=b.parent_workspace_id AND child.workspace_id=b.workspace_id
      AND parent.state='retained' AND child.state='owned' AND parent.branch=child.branch
      AND parent.head=child.head AND child.head=b.worktree_head
      AND NEW.repository_identity=OLD.repository_identity AND OLD.state='running' AND NEW.state='running'
)
BEGIN SELECT RAISE(ABORT,'task branch transfer requires the verified child'); END;

CREATE TABLE snapshots (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    kind TEXT NOT NULL,
    snapshot_base TEXT NOT NULL,
    manifest_hash TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    complete INTEGER NOT NULL,
    incomplete_reason TEXT,
    created_at TEXT NOT NULL,
    original_base TEXT,
    candidate_head TEXT,
    source_role_generation_id TEXT REFERENCES role_generations(id),
    source_settings_revision INTEGER,
    workspace_id TEXT REFERENCES workspaces(id),
    workspace_hash TEXT,
    UNIQUE(attempt_id, kind, manifest_hash)
);

CREATE TABLE freeze_intents (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    kind TEXT NOT NULL,
    source_role_generation_id TEXT REFERENCES role_generations(id),
    state TEXT NOT NULL,
    result_snapshot_id TEXT REFERENCES snapshots(id),
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX one_active_freeze_per_attempt
ON freeze_intents(attempt_id)
WHERE state IN ('reserved','capturing','recovery_required');
CREATE INDEX freeze_intents_state ON freeze_intents(state, updated_at);

CREATE TABLE local_review_rounds (
    freeze_id TEXT PRIMARY KEY REFERENCES freeze_intents(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    draft_id TEXT NOT NULL UNIQUE,
    draft_json TEXT NOT NULL,
    parent TEXT NOT NULL,
    proof TEXT NOT NULL,
    snapshot_id TEXT REFERENCES snapshots(id),
    candidate_hash TEXT,
    commit_oid TEXT,
    tree TEXT,
    subject TEXT,
    changed INTEGER NOT NULL DEFAULT 0,
    resume_id TEXT UNIQUE,
    resume_version INTEGER,
    CHECK ((snapshot_id IS NULL) = (candidate_hash IS NULL))
);
CREATE INDEX local_review_attempt ON local_review_rounds(attempt_id);

CREATE TABLE cleanup_baselines (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    fingerprint TEXT NOT NULL,
    entries_json TEXT NOT NULL CHECK(json_valid(entries_json))
);
CREATE TABLE restored_parked_claims (
    claim_id TEXT PRIMARY KEY REFERENCES claims(id),
    evidence TEXT NOT NULL
);

CREATE TABLE workspace_cleanup (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    state TEXT NOT NULL CHECK(state IN ('workspace_retained','cleanup_held','workspace_cleaned','result_discarded')),
    reason TEXT NOT NULL,
    remaining_count INTEGER NOT NULL,
    bytes INTEGER,
    intent TEXT
);
CREATE TRIGGER keep_retirement BEFORE UPDATE ON workspace_cleanup
WHEN OLD.state IN ('workspace_cleaned','result_discarded')
BEGIN SELECT RAISE(ABORT,'workspace retirement is final'); END;
CREATE TRIGGER retired_attempt BEFORE INSERT ON attempts
WHEN EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=NEW.task_id AND intent IS NOT NULL)
BEGIN SELECT RAISE(ABORT,'workspace retirement has started'); END;
CREATE TRIGGER retired_claim BEFORE INSERT ON claims
WHEN EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=NEW.task_id AND intent IS NOT NULL)
BEGIN SELECT RAISE(ABORT,'workspace retirement has started'); END;
CREATE TRIGGER retired_task BEFORE UPDATE OF lifecycle ON tasks
WHEN NEW.lifecycle NOT IN ('done','cancelled')
 AND EXISTS(SELECT 1 FROM workspace_cleanup WHERE task_id=NEW.id AND intent IS NOT NULL)
BEGIN SELECT RAISE(ABORT,'workspace retirement has started'); END;

CREATE VIEW sealed_local_candidates AS
SELECT DISTINCT r.attempt_id,r.candidate_hash,r.snapshot_id
FROM local_review_rounds r JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='complete'
JOIN task_branch_owners o ON o.attempt_id=r.attempt_id AND o.state='owned' AND o.head=r.commit_oid
JOIN snapshots s ON s.id=r.snapshot_id AND s.attempt_id=r.attempt_id AND s.complete=1
  AND s.workspace_id=o.workspace_id AND s.candidate_head=o.head AND s.kind='candidate'
  AND s.manifest_hash=r.candidate_hash AND s.workspace_hash=r.candidate_hash
WHERE f.result_snapshot_id=r.snapshot_id AND NOT EXISTS (
    SELECT 1 FROM local_review_rounds p WHERE p.attempt_id=r.attempt_id AND p.snapshot_id IS NULL
);

CREATE TABLE import_records (
    source_identity TEXT PRIMARY KEY,
    source_hash TEXT NOT NULL,
    result_json TEXT NOT NULL,
    imported_at TEXT NOT NULL,
    preview_json TEXT NOT NULL DEFAULT '{}'
);

-- Consuming an idea clears its text and keeps the ID spent across retries.
CREATE TABLE ideas (
    id TEXT PRIMARY KEY COLLATE NOCASE NOT NULL,
    version INTEGER NOT NULL CHECK(version > 0),
    snapshot_json TEXT CHECK(snapshot_json IS NULL OR
        (json_valid(snapshot_json) AND json_extract(snapshot_json,'$.id') IS id
          AND json_extract(snapshot_json,'$.version') IS version)),
    converted_task_id TEXT,
    updated_at TEXT NOT NULL,
    CHECK(snapshot_json IS NULL OR converted_task_id IS NULL)
);

CREATE TABLE task_ends (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id),
    end_id TEXT NOT NULL UNIQUE,
    version INTEGER NOT NULL,
    choice TEXT NOT NULL CHECK(choice IN ('keep','start_over')),
    phase TEXT NOT NULL CHECK(phase IN ('stopping','held','ended')),
    reason TEXT NOT NULL,
    scope_hash TEXT NOT NULL,
    review_key TEXT NOT NULL,
    draft_id TEXT,
    stop_started_at TEXT,
    updated_at TEXT NOT NULL,
    CHECK(draft_id IS NULL OR (choice='start_over' AND phase='ended'))
);

-- A task-scoped preparation can own a separate fixture attempt.
CREATE VIEW task_end_attempts AS
SELECT e.task_id,e.phase,a.id AS attempt_id
FROM task_ends e JOIN attempts a ON a.task_id=e.task_id
UNION
SELECT e.task_id,e.phase,p.attempt_id FROM task_ends e
JOIN trip_runtime_admissions r ON r.task_id=e.task_id
JOIN trip_runtime_probes p ON p.admission_id=r.id
JOIN attempts a ON a.id=p.attempt_id
JOIN trip_setup_operations s ON s.id=a.setup_operation_id AND s.project_id=r.project_id
    AND s.validation_task_id=a.task_id AND s.fixture_project_id=p.fixture_project_id
JOIN projects f ON f.id=s.fixture_project_id AND f.internal_purpose='trip_setup_fixture'
JOIN tasks t ON t.id=e.task_id AND t.project_id=r.project_id
WHERE EXISTS(SELECT 1 FROM trip_setup_permits x WHERE x.attempt_id=a.id
    AND x.purpose='runtime_probe' AND x.nonce=p.nonce AND x.role=p.role);

CREATE TABLE task_start_requests (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    start_id TEXT NOT NULL UNIQUE,
    version INTEGER NOT NULL,
    branch TEXT,
    scope_hash TEXT NOT NULL
);

CREATE TABLE project_starting_branches (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK(version>=0),
    branch TEXT,
    checkout_json TEXT NOT NULL CHECK(json_valid(checkout_json))
);

CREATE TABLE delivery_repositories (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    registration TEXT NOT NULL,
    repository TEXT NOT NULL,
    version INTEGER NOT NULL CHECK(version > 0)
);

CREATE TABLE task_starting_branches (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    branch TEXT,
    selected_tip TEXT
);

CREATE TRIGGER task_inherit_starting_branch AFTER INSERT ON tasks BEGIN
    INSERT INTO task_starting_branches(task_id,branch)
        SELECT NEW.id,branch FROM project_starting_branches WHERE project_id=NEW.project_id;
END;

CREATE TABLE task_workspace_plans (
    task_id TEXT PRIMARY KEY NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    reviewed_base TEXT NOT NULL,
    review_json TEXT NOT NULL CHECK(json_valid(review_json)),
    explicit_review INTEGER NOT NULL CHECK(explicit_review IN (0,1)),
    reserved_base TEXT
);

CREATE TABLE workspace_setup_runs (
    workspace_id TEXT PRIMARY KEY NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK(state IN ('preparing','ready','failed')),
    inventory_json TEXT NOT NULL CHECK(json_valid(inventory_json))
);

CREATE TABLE scheduler_projects (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    last_claimed_at TEXT
);

-- Configuration and execution

CREATE TABLE config_revisions (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    revision INTEGER NOT NULL,
    config_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(attempt_id, revision)
);

CREATE TABLE workflow_definitions (
    id TEXT PRIMARY KEY,
    family TEXT NOT NULL CHECK(family IN ('trip','single_agent')),
    version TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    definition_text TEXT NOT NULL,
    evaluator_id TEXT NOT NULL,
    evaluator_revision INTEGER NOT NULL CHECK(evaluator_revision > 0),
    result_schema_revision INTEGER NOT NULL CHECK(result_schema_revision > 0),
    check_requirement TEXT NOT NULL CHECK(check_requirement IN ('none','selected')),
    provenance TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(family, version)
);

CREATE TABLE execution_config_revisions (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    revision INTEGER NOT NULL CHECK(revision > 0),
    config_json TEXT NOT NULL CHECK(json_valid(config_json)),
    content_hash TEXT NOT NULL,
    approved_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(project_id, revision)
);

CREATE TABLE execution_verification_checks (
    id TEXT PRIMARY KEY,
    execution_config_revision_id TEXT NOT NULL REFERENCES execution_config_revisions(id),
    check_key TEXT NOT NULL,
    command_kind TEXT NOT NULL CHECK(command_kind IN ('exact_argv','exact_shell')),
    executable TEXT,
    arguments_json TEXT,
    shell_command TEXT,
    cwd TEXT NOT NULL,
    timeout_seconds INTEGER NOT NULL CHECK(timeout_seconds > 0),
    acceptance_rows_json TEXT NOT NULL,
    relevant_inputs_json TEXT NOT NULL,
    invalidation_json TEXT NOT NULL,
    original_text TEXT NOT NULL,
    UNIQUE(execution_config_revision_id, check_key)
);

CREATE TABLE project_workflow_defaults (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    family TEXT NOT NULL CHECK(family IN ('trip','single_agent')),
    definition_id TEXT REFERENCES workflow_definitions(id),
    version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
    updated_at TEXT NOT NULL,
    preset TEXT NOT NULL DEFAULT 'single_agent'
        CHECK(preset IN ('single_agent','repository_research','build_and_review')),
    CHECK((family = 'trip') = (definition_id IS NULL))
);

CREATE TABLE task_workflow_selections (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    family TEXT NOT NULL CHECK(family IN ('trip','single_agent')),
    definition_id TEXT REFERENCES workflow_definitions(id),
    execution_config_revision_id TEXT REFERENCES execution_config_revisions(id),
    profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    check_ids_json TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(check_ids_json)),
    selection_revision INTEGER NOT NULL CHECK(selection_revision > 0),
    selection_hash TEXT NOT NULL,
    admission_state TEXT NOT NULL CHECK(admission_state IN ('draft','admitted','invalidated')),
    admitted_task_version INTEGER,
    admission_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    workspace_mode TEXT NOT NULL DEFAULT 'isolated_worktree'
        CHECK(workspace_mode IN ('isolated_worktree','main_checkout')),
    preset TEXT NOT NULL DEFAULT 'single_agent'
        CHECK(preset IN ('single_agent','repository_research','build_and_review')),
    reviewer_profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    allow_parallel INTEGER NOT NULL DEFAULT 0
        CHECK (allow_parallel IN (0,1) AND (allow_parallel=0 OR workspace_mode='isolated_worktree')),
    CHECK((family = 'trip') = (definition_id IS NULL)),
    CHECK(family = 'single_agent' OR (execution_config_revision_id IS NULL
        AND profile_revision_id IS NULL AND check_ids_json = '[]')),
    CHECK(admission_state != 'admitted' OR admitted_task_version IS NOT NULL)
);
CREATE INDEX task_workflow_selections_admission ON task_workflow_selections(admission_state, family);

CREATE TABLE workflow_run_bindings (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    family TEXT NOT NULL CHECK(family IN ('trip','single_agent')),
    definition_id TEXT REFERENCES workflow_definitions(id),
    definition_hash TEXT,
    definition_state TEXT NOT NULL CHECK(definition_state IN ('available','unavailable')),
    evaluator_revision INTEGER NOT NULL CHECK(evaluator_revision > 0),
    execution_config_revision_id TEXT REFERENCES execution_config_revisions(id),
    execution_config_hash TEXT,
    selection_hash TEXT NOT NULL,
    scope_hash TEXT NOT NULL,
    parent_attempt_id TEXT REFERENCES attempts(id),
    source_snapshot_id TEXT REFERENCES snapshots(id),
    created_at TEXT NOT NULL,
    research_snapshot_id TEXT REFERENCES snapshots(id),
    CHECK(definition_state = 'unavailable' OR (definition_id IS NOT NULL AND definition_hash IS NOT NULL)),
    CHECK((parent_attempt_id IS NULL) = (source_snapshot_id IS NULL))
);

CREATE TABLE workflow_check_selections (
    attempt_id TEXT NOT NULL REFERENCES workflow_run_bindings(attempt_id),
    revision INTEGER NOT NULL CHECK(revision > 0),
    check_id TEXT NOT NULL REFERENCES execution_verification_checks(id),
    selected_by TEXT NOT NULL CHECK(selected_by = 'human'),
    created_at TEXT NOT NULL,
    PRIMARY KEY(attempt_id, revision, check_id)
);

CREATE TABLE workflow_check_authorizations (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES workflow_run_bindings(attempt_id),
    check_id TEXT NOT NULL REFERENCES execution_verification_checks(id),
    selected_revision INTEGER NOT NULL,
    exact_command_hash TEXT NOT NULL,
    scope_hash TEXT NOT NULL,
    decision TEXT NOT NULL CHECK(decision IN ('authorized','denied')),
    lifetime TEXT NOT NULL CHECK(lifetime IN ('once','run')),
    created_at TEXT NOT NULL,
    consumed_at TEXT
);

CREATE TABLE workflow_result_acceptances (
    id TEXT PRIMARY KEY,
    result_binding_id TEXT NOT NULL UNIQUE REFERENCES workflow_result_bindings(id),
    operation_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    decision TEXT NOT NULL CHECK(decision IN ('accepted','changes_requested')),
    expected_task_version INTEGER NOT NULL,
    candidate_hash TEXT NOT NULL,
    definition_hash TEXT NOT NULL,
    profile_binding_hash TEXT NOT NULL,
    criteria_hash TEXT NOT NULL,
    check_receipts_json TEXT NOT NULL CHECK(json_valid(check_receipts_json)),
    feedback TEXT,
    child_attempt_id TEXT REFERENCES attempts(id),
    created_at TEXT NOT NULL,
    CHECK(decision = 'accepted' OR (length(trim(COALESCE(feedback,''))) > 0))
);

CREATE TABLE workflow_run_profiles (
    attempt_id TEXT NOT NULL REFERENCES workflow_run_bindings(attempt_id),
    slot_key TEXT NOT NULL CHECK(slot_key IN ('single_agent','single_agent_reviewer')),
    profile_revision_id TEXT NOT NULL REFERENCES agent_profile_revisions(id),
    admission_id TEXT NOT NULL REFERENCES profile_admissions(id),
    policy_hash TEXT NOT NULL,
    session_contract TEXT NOT NULL CHECK(session_contract IN ('retained','fresh')),
    profile_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(attempt_id,slot_key),
    CHECK(slot_key != 'single_agent_reviewer' OR session_contract='fresh')
);

CREATE TABLE execution_bindings (
    role_generation_id TEXT PRIMARY KEY REFERENCES role_generations(id),
    attempt_id TEXT NOT NULL,
    slot_key TEXT NOT NULL,
    actor TEXT NOT NULL CHECK(actor IN ('single_agent','single_agent_reviewer')),
    policy_hash TEXT NOT NULL,
    session_contract TEXT NOT NULL CHECK(session_contract IN ('retained','fresh')),
    channel_operations_json TEXT NOT NULL CHECK(json_valid(channel_operations_json)),
    created_at TEXT NOT NULL,
    FOREIGN KEY(attempt_id,slot_key) REFERENCES workflow_run_profiles(attempt_id,slot_key),
    CHECK(actor=slot_key)
);

CREATE TABLE workflow_result_bindings (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES workflow_run_bindings(attempt_id),
    role_result_id TEXT NOT NULL UNIQUE REFERENCES role_results(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    transcript_epoch TEXT NOT NULL,
    criteria_hash TEXT NOT NULL,
    evidence_hash TEXT NOT NULL,
    profile_binding_hash TEXT NOT NULL,
    selected_check_revision INTEGER NOT NULL CHECK(selected_check_revision >= 0),
    snapshot_id TEXT REFERENCES snapshots(id),
    candidate_hash TEXT,
    state TEXT NOT NULL CHECK(state IN ('pending_quiescence','awaiting_checks','awaiting_human',
        'awaiting_review','review_running','review_changes_requested','review_blocked',
        'accepted','changes_requested','superseded')),
    state_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(state IN ('pending_quiescence','superseded') OR (snapshot_id IS NOT NULL AND candidate_hash IS NOT NULL))
);
CREATE UNIQUE INDEX workflow_result_bindings_one_current ON workflow_result_bindings(attempt_id)
WHERE state IN ('pending_quiescence','awaiting_checks','awaiting_review','review_running','review_changes_requested','review_blocked','awaiting_human');
CREATE INDEX workflow_result_bindings_attempt ON workflow_result_bindings(attempt_id,created_at);

CREATE TABLE workflow_execution_boundaries (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    transcript_epoch TEXT NOT NULL,
    process_identity_hash TEXT NOT NULL,
    process_identity_json TEXT NOT NULL CHECK(json_valid(process_identity_json)),
    kind TEXT NOT NULL CHECK(kind IN ('started','ended')),
    observed_at TEXT NOT NULL,
    UNIQUE(session_id,role_generation_id,transcript_epoch,process_identity_hash,kind)
);
CREATE INDEX workflow_execution_boundaries_generation
ON workflow_execution_boundaries(role_generation_id,session_id,transcript_epoch);

CREATE TABLE workflow_execution_boundary_conflicts (
    boundary_id TEXT NOT NULL REFERENCES workflow_execution_boundaries(id),
    fact_hash TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    PRIMARY KEY(boundary_id,fact_hash)
);

-- Profiles, provider checks and availability

CREATE TABLE agent_profiles (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    display_name TEXT NOT NULL,
    current_revision_id TEXT REFERENCES agent_profile_revisions(id),
    version INTEGER NOT NULL DEFAULT 1 CHECK(version > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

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

-- Local preflight is scoped separately from reusable qualification evidence.
CREATE TABLE first_use_bindings (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    task_id TEXT REFERENCES tasks(id),
    setup_operation_id TEXT REFERENCES trip_setup_operations(id),
    config_revision_id TEXT REFERENCES trip_config_revisions(id),
    execution_config_revision_id TEXT REFERENCES execution_config_revisions(id),
    configuration_hash TEXT NOT NULL CHECK(length(configuration_hash)>0),
    role TEXT NOT NULL CHECK(role IN ('manager','explorer','plan_reviewer','implementer',
                                      'code_reviewer','final_verifier','single_agent')),
    provider TEXT NOT NULL CHECK(provider IN ('codex','claude','agy')),
    executable_version TEXT NOT NULL CHECK(length(executable_version)>0),
    executable_sha256 TEXT NOT NULL CHECK(length(executable_sha256)=64 AND executable_sha256 NOT GLOB '*[^0-9a-f]*'),
    signed_mapping_hash TEXT NOT NULL CHECK(length(signed_mapping_hash)>0),
    capability_key TEXT NOT NULL CHECK(length(capability_key)>0),
    capability_identity_json TEXT NOT NULL CHECK(json_type(capability_identity_json)='object'),
    profile_hash TEXT NOT NULL CHECK(length(profile_hash)>0),
    adapter_hash TEXT NOT NULL CHECK(length(adapter_hash)>0),
    permission_policy TEXT NOT NULL CHECK(permission_policy=CASE
        WHEN role IN ('implementer','single_agent') THEN 'workspace_write' ELSE 'read_only' END),
    workspace_mode TEXT NOT NULL CHECK(workspace_mode='isolated_worktree'),
    preflight_revision INTEGER NOT NULL CHECK(preflight_revision>0),
    preflight_json TEXT NOT NULL CHECK(json_type(preflight_json)='object' AND preflight_json!='{}'),
    observed_at TEXT NOT NULL,
    invalidated_at TEXT,
    invalidation_reason TEXT,
    CHECK((invalidated_at IS NULL)=(invalidation_reason IS NULL)),
    CHECK((role='single_agent' AND execution_config_revision_id IS NOT NULL
            AND config_revision_id IS NULL AND setup_operation_id IS NULL)
       OR (role!='single_agent' AND execution_config_revision_id IS NULL
            AND (config_revision_id IS NOT NULL OR setup_operation_id IS NOT NULL))),
    UNIQUE(id,capability_key,execution_config_revision_id,project_id),
    UNIQUE(id,capability_key,role)
);
CREATE INDEX first_use_scope ON first_use_bindings(project_id,role,capability_key)
    WHERE invalidated_at IS NULL;

CREATE TABLE first_use_observations (
    binding_id TEXT NOT NULL REFERENCES first_use_bindings(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    transcript_epoch TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK(outcome IN ('observed','inconclusive','unsupported')),
    observation_json TEXT NOT NULL CHECK(json_type(observation_json)='object' AND observation_json!='{}'),
    observed_at TEXT NOT NULL,
    PRIMARY KEY(binding_id,session_id,transcript_epoch)
);

CREATE TABLE profile_admissions (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    profile_revision_id TEXT NOT NULL REFERENCES agent_profile_revisions(id),
    execution_config_revision_id TEXT NOT NULL REFERENCES execution_config_revisions(id),
    policy_hash TEXT NOT NULL,
    adapter_hash TEXT NOT NULL,
    session_contract TEXT NOT NULL CHECK(session_contract IN ('retained','fresh')),
    capability_key TEXT,
    proof_hash TEXT,
    first_use_id TEXT,
    prepared_scope_hash TEXT NOT NULL,
    pending_proof_revision TEXT CHECK(pending_proof_revision IS NULL OR length(pending_proof_revision)=64),
    -- The disposable task whose run proves this pending admission natively.
    probe_task_id TEXT REFERENCES tasks(id),
    state TEXT NOT NULL CHECK(state IN ('pending','activated','invalidated')),
    state_reason TEXT,
    activated_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(first_use_id,capability_key,execution_config_revision_id,project_id)
        REFERENCES first_use_bindings(id,capability_key,execution_config_revision_id,project_id),
    CHECK(first_use_id IS NULL OR (proof_hash IS NULL AND capability_key IS NOT NULL)),
    CHECK(state != 'activated' OR (capability_key IS NOT NULL AND activated_at IS NOT NULL
        AND (proof_hash IS NOT NULL OR first_use_id IS NOT NULL)))
);
CREATE UNIQUE INDEX profile_admissions_one_activated
ON profile_admissions(profile_revision_id, execution_config_revision_id)
WHERE state = 'activated';

CREATE TABLE capabilities (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    executable_version TEXT NOT NULL,
    role TEXT NOT NULL,
    mode TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    status TEXT NOT NULL,
    evidence_reference TEXT,
    gaps_json TEXT NOT NULL DEFAULT '[]',
    checked_at TEXT NOT NULL,
    hook_hash TEXT,
    proof_json TEXT NOT NULL DEFAULT '{}',
    UNIQUE(provider, executable_version, role, mode, config_hash)
);

CREATE TABLE project_profile_sets (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    current_revision INTEGER NOT NULL CHECK(current_revision >= 1),
    version INTEGER NOT NULL CHECK(version >= 1),
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(project_id, name)
);

CREATE TABLE project_profile_set_revisions (
    id TEXT PRIMARY KEY,
    profile_set_id TEXT NOT NULL REFERENCES project_profile_sets(id),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    roles_json TEXT NOT NULL CHECK(json_valid(roles_json) AND json_type(roles_json)='object'),
    config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    configuration_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(profile_set_id, revision)
);

CREATE TABLE provider_validation_batches (
    id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    preview_hash TEXT NOT NULL,
    selection_json TEXT NOT NULL CHECK(json_valid(selection_json)),
    max_fresh_calls INTEGER NOT NULL CHECK(max_fresh_calls >= 0),
    native_calls_authorized INTEGER NOT NULL CHECK(native_calls_authorized IN (0,1)),
    state TEXT NOT NULL CHECK(state IN ('running','cancel_requested','finished','cancelled')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE TABLE provider_validation_invocations (
    id TEXT PRIMARY KEY,
    batch_id TEXT NOT NULL REFERENCES provider_validation_batches(id),
    ordinal INTEGER NOT NULL CHECK(ordinal >= 0),
    provider TEXT NOT NULL CHECK(provider IN ('codex','claude')),
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    evidence_key TEXT NOT NULL,
    scope_root TEXT,
    nonce_hash TEXT,
    state TEXT NOT NULL CHECK(state IN ('pending','reserved','running','succeeded','failed',
        'delivery_unknown','cancel_requested','cancelled','skipped')),
    failure_reason TEXT,
    result_hash TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    finished_at TEXT,
    UNIQUE(batch_id, ordinal)
);
CREATE INDEX provider_validation_invocations_state ON provider_validation_invocations(state, batch_id);

CREATE TABLE provider_observations (
    id TEXT PRIMARY KEY,
    batch_id TEXT REFERENCES provider_validation_batches(id),
    invocation_id TEXT REFERENCES provider_validation_invocations(id),
    provider TEXT NOT NULL CHECK(provider IN ('codex','claude')),
    kind TEXT NOT NULL CHECK(kind IN ('installation','authentication','model_metadata','model_access')),
    evidence_key TEXT NOT NULL,
    identity_key TEXT NOT NULL,
    executable_path TEXT,
    executable_fingerprint_hash TEXT,
    executable_version TEXT,
    adapter_id TEXT NOT NULL,
    adapter_mode TEXT NOT NULL,
    account_identity TEXT,
    account_identity_state TEXT NOT NULL CHECK(account_identity_state IN ('validated','unavailable')),
    config_identity_hash TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    outcome TEXT NOT NULL CHECK(outcome IN ('succeeded','failed','unknown','unqualified')),
    reason TEXT NOT NULL,
    detail_json TEXT NOT NULL CHECK(json_valid(detail_json)),
    observed_at TEXT NOT NULL,
    expires_at TEXT,
    invalidated_at TEXT,
    invalidation_reason TEXT,
    CHECK((account_identity_state = 'validated') = (account_identity IS NOT NULL)),
    CHECK(kind != 'model_access' OR (invocation_id IS NOT NULL AND model IS NOT NULL
        AND expires_at IS NOT NULL))
);
CREATE INDEX provider_observations_current
ON provider_observations(provider, kind, evidence_key, observed_at)
WHERE invalidated_at IS NULL;

CREATE TABLE provider_failure_holds (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    transcript_epoch TEXT NOT NULL,
    accepted_hook_event_id TEXT REFERENCES hook_events(id),
    source TEXT NOT NULL DEFAULT 'failure_hook' CHECK(source IN ('failure_hook','codex_history')),
    failure_hook_event_id TEXT UNIQUE REFERENCES hook_events(id),
    history_observation_id TEXT UNIQUE REFERENCES audit_events(id),
    failure_kind TEXT NOT NULL,
    attribution TEXT NOT NULL,
    created_at TEXT NOT NULL,
    expires_at TEXT,
    state TEXT NOT NULL CHECK(state IN ('active','human_released','superseded')),
    resolved_at TEXT,
    resolution_kind TEXT CHECK(resolution_kind IN ('human_release','accepted_turn','role_replacement')),
    resolution_ref TEXT,
    CHECK((source='failure_hook' AND failure_hook_event_id IS NOT NULL
             AND history_observation_id IS NULL
             AND attribution IN ('prompt_id_matched','arrival_order','startup_invocation'))
        OR (source='codex_history' AND history_observation_id IS NOT NULL
             AND failure_hook_event_id IS NULL AND accepted_hook_event_id IS NOT NULL
             AND attribution='accepted_turn_history')),
    CHECK((state='active') = (resolved_at IS NULL)),
    CHECK((resolved_at IS NULL) = (resolution_kind IS NULL))
);
CREATE INDEX provider_failure_holds_attempt ON provider_failure_holds(attempt_id, state);
CREATE INDEX provider_failure_holds_session ON provider_failure_holds(session_id, state);

CREATE TABLE codex_usage_observations (
    provider TEXT NOT NULL CHECK(provider='codex'),
    native_thread_id TEXT NOT NULL,
    native_turn_id TEXT NOT NULL,
    response_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    transcript_epoch TEXT NOT NULL,
    invocation_start INTEGER NOT NULL,
    accepted_hook_event_id TEXT NOT NULL REFERENCES hook_events(id),
    input_tokens INTEGER NOT NULL CHECK(input_tokens BETWEEN 0 AND 9007199254740991),
    cached_input_tokens INTEGER NOT NULL CHECK(cached_input_tokens BETWEEN 0 AND input_tokens),
    cache_write_input_tokens INTEGER CHECK(cache_write_input_tokens BETWEEN 0 AND 9007199254740991),
    output_tokens INTEGER NOT NULL CHECK(output_tokens BETWEEN 0 AND 9007199254740991),
    reasoning_output_tokens INTEGER NOT NULL CHECK(reasoning_output_tokens BETWEEN 0 AND output_tokens),
    total_tokens INTEGER NOT NULL CHECK(total_tokens BETWEEN 0 AND 9007199254740991),
    source_version TEXT NOT NULL,
    contract_revision TEXT NOT NULL,
    source_identity_json TEXT NOT NULL,
    received_at TEXT NOT NULL,
    invalid INTEGER NOT NULL DEFAULT 0 CHECK(invalid IN (0,1)),
    conflict_owners_json TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(conflict_owners_json)),
    UNIQUE(provider,native_thread_id,native_turn_id,response_id)
);
CREATE INDEX codex_usage_task ON codex_usage_observations(task_id);
CREATE INDEX codex_usage_session_turn ON codex_usage_observations(session_id,accepted_hook_event_id);
CREATE INDEX codex_usage_invalid ON codex_usage_observations(invalid) WHERE invalid=1;

-- TRIP setup and runtime

CREATE TABLE trip_project_state (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    readiness TEXT NOT NULL,
    reason TEXT NOT NULL,
    detected_installation TEXT NOT NULL,
    detected_json TEXT NOT NULL DEFAULT '{}',
    setup_operation_id TEXT,
    active_config_revision_id TEXT,
    workflow_id TEXT,
    package_version TEXT,
    upstream_source_hash TEXT,
    overlay_hash TEXT,
    manifest_hash TEXT,
    activated_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE trip_config_revisions (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    revision INTEGER NOT NULL,
    state TEXT NOT NULL,
    config_json TEXT NOT NULL,
    adapters_json TEXT NOT NULL,
    preflight_json TEXT NOT NULL,
    verification_json TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    overlay_hash TEXT NOT NULL,
    configuration_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    activated_at TEXT,
    UNIQUE(project_id, revision)
);

CREATE TABLE trip_setup_operations (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    fixture_project_id TEXT REFERENCES projects(id),
    validation_task_id TEXT REFERENCES tasks(id),
    discovery_attempt_id TEXT REFERENCES attempts(id),
    probe_attempt_id TEXT REFERENCES attempts(id),
    state TEXT NOT NULL,
    target_inventory_json TEXT NOT NULL,
    proposal_json TEXT NOT NULL,
    proposal_hash TEXT,
    guidance_base_revision TEXT CHECK(guidance_base_revision IS NULL OR
        (length(guidance_base_revision) IN (40,64) AND guidance_base_revision NOT GLOB '*[^0-9a-f]*')),
    guidance_hash TEXT CHECK((guidance_hash IS NULL)=(guidance_base_revision IS NULL)
        AND (guidance_hash IS NULL OR length(guidance_hash)=64)),
    selected_profiles_hash TEXT,
    probe_authorized_at TEXT,
    install_authorized_at TEXT,
    approved_preimages_hash TEXT,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    final_source_set_hash TEXT,
    approved_source_set_hash TEXT,
    finalized_at TEXT,
    supersedes_setup_operation_id TEXT REFERENCES trip_setup_operations(id)
);
CREATE UNIQUE INDEX one_active_trip_setup
ON trip_setup_operations(project_id)
WHERE state NOT IN ('activated','aborted','superseded');
CREATE INDEX trip_setup_state ON trip_setup_operations(state, updated_at);
CREATE INDEX trip_setup_supersession
ON trip_setup_operations(supersedes_setup_operation_id);

CREATE TABLE trip_setup_permits (
    id TEXT PRIMARY KEY,
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    fixture_project_id TEXT NOT NULL REFERENCES projects(id),
    fixture_repository_identity TEXT NOT NULL,
    role TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    settings_revision INTEGER NOT NULL,
    purpose TEXT NOT NULL,
    approved_action TEXT NOT NULL,
    nonce TEXT,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT
);

CREATE TABLE trip_setup_profile_selections (
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    role TEXT NOT NULL,
    selection_state TEXT NOT NULL,
    profile_json TEXT,
    profile_hash TEXT,
    selected_at TEXT,
    PRIMARY KEY(setup_operation_id, role)
);

CREATE TABLE trip_setup_reads (
    id TEXT PRIMARY KEY,
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    relative_path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(setup_operation_id, role_generation_id, relative_path)
);

CREATE TABLE trip_apply_journal (
    id TEXT PRIMARY KEY,
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    relative_path TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    expected_preimage_hash TEXT,
    observed_preimage_hash TEXT,
    staged_path TEXT NOT NULL,
    state TEXT NOT NULL,
    created_by_operation INTEGER NOT NULL DEFAULT 0,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(setup_operation_id, relative_path)
);
CREATE INDEX trip_journal_state ON trip_apply_journal(setup_operation_id, state);

CREATE TABLE trip_preflight_receipts (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    profile_id TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    provider TEXT NOT NULL,
    role TEXT NOT NULL,
    authority TEXT NOT NULL,
    session_mode TEXT NOT NULL,
    generation_id TEXT NOT NULL,
    result TEXT NOT NULL,
    model_evidence TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    capability_key TEXT,
    capability_identity_json TEXT,
    adapter_hash TEXT,
    UNIQUE(setup_operation_id, profile_id, generation_id)
);

CREATE TABLE trip_frozen_install_files (
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    relative_path TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    preimage_hash TEXT,
    source_bytes BLOB NOT NULL,
    preimage_bytes BLOB,
    PRIMARY KEY(setup_operation_id, relative_path)
);

CREATE TABLE trip_setup_proof_reuse (
    setup_operation_id TEXT NOT NULL REFERENCES trip_setup_operations(id),
    role TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    source_receipt_id TEXT NOT NULL REFERENCES trip_preflight_receipts(id),
    approved_at TEXT NOT NULL,
    PRIMARY KEY(setup_operation_id, role)
);

CREATE TABLE trip_task_profile_activations (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    role TEXT NOT NULL,
    settings_id TEXT NOT NULL REFERENCES role_settings(id),
    settings_revision INTEGER NOT NULL,
    profile_json TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    project_config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    project_configuration_hash TEXT NOT NULL,
    adapter_name TEXT NOT NULL,
    adapter_hash TEXT NOT NULL,
    capability_id TEXT REFERENCES capabilities(id),
    capability_key TEXT NOT NULL,
    capability_proof_hash TEXT,
    first_use_id TEXT,
    activated_at TEXT NOT NULL,
    FOREIGN KEY(first_use_id,capability_key,role) REFERENCES first_use_bindings(id,capability_key,role),
    CHECK((first_use_id IS NULL AND capability_id IS NOT NULL AND capability_proof_hash IS NOT NULL)
       OR (first_use_id IS NOT NULL AND capability_id IS NULL AND capability_proof_hash IS NULL)),
    UNIQUE(task_id, role, settings_revision, project_config_revision_id, adapter_hash, capability_id, capability_key, capability_proof_hash)
);
CREATE UNIQUE INDEX trip_task_profile_first_use
ON trip_task_profile_activations(task_id,role,settings_revision,project_config_revision_id,adapter_hash,first_use_id)
WHERE first_use_id IS NOT NULL;
CREATE INDEX trip_task_profile_revision
ON trip_task_profile_activations(task_id, role, settings_revision);

CREATE TABLE trip_attempt_profiles (
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role TEXT NOT NULL,
    settings_revision INTEGER NOT NULL,
    activation_id TEXT REFERENCES trip_task_profile_activations(id),
    source TEXT NOT NULL,
    profile_json TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    project_config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    project_configuration_hash TEXT NOT NULL,
    adapter_name TEXT NOT NULL,
    adapter_hash TEXT NOT NULL,
    capability_id TEXT REFERENCES capabilities(id),
    capability_key TEXT NOT NULL,
    capability_proof_hash TEXT,
    first_use_id TEXT,
    bound_at TEXT NOT NULL,
    FOREIGN KEY(first_use_id,capability_key,role) REFERENCES first_use_bindings(id,capability_key,role),
    CHECK((first_use_id IS NULL AND capability_id IS NOT NULL AND capability_proof_hash IS NOT NULL)
       OR (first_use_id IS NOT NULL AND capability_id IS NULL AND capability_proof_hash IS NULL)),
    PRIMARY KEY(attempt_id, role)
);

CREATE TABLE trip_runtime_admissions (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    task_id TEXT REFERENCES tasks(id),
    scope_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    fresh_call_count INTEGER NOT NULL,
    authorized_at TEXT,
    failure_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX trip_runtime_admission_project
ON trip_runtime_admissions(project_id, updated_at);

CREATE TABLE trip_runtime_probes (
    admission_id TEXT NOT NULL REFERENCES trip_runtime_admissions(id),
    role TEXT NOT NULL,
    settings_revision INTEGER,
    launch_config_json TEXT NOT NULL,
    profile_json TEXT NOT NULL,
    profile_hash TEXT NOT NULL,
    project_config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    project_configuration_hash TEXT NOT NULL,
    adapter_name TEXT NOT NULL,
    adapter_hash TEXT NOT NULL,
    capability_key TEXT NOT NULL,
    capability_identity_json TEXT NOT NULL,
    fixture_project_id TEXT NOT NULL REFERENCES projects(id),
    fixture_repository_identity TEXT NOT NULL,
    fixture_root TEXT NOT NULL,
    attempt_id TEXT REFERENCES attempts(id),
    workspace_path TEXT,
    service_sentinel_path TEXT,
    control_socket_path TEXT,
    nonce TEXT NOT NULL,
    state TEXT NOT NULL,
    session_id TEXT REFERENCES sessions(id),
    capability_id TEXT REFERENCES capabilities(id),
    failure_reason TEXT,
    published_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    cmux_socket_path TEXT,
    PRIMARY KEY(admission_id, role)
);

CREATE TABLE trip_legacy_migrations (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    from_workflow_id TEXT NOT NULL,
    to_workflow_id TEXT NOT NULL,
    preserved_json TEXT NOT NULL,
    reviewed_plan_hash TEXT NOT NULL,
    config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    authorized_at TEXT NOT NULL,
    target_workflow_hash TEXT,
    target_source_hash TEXT,
    target_overlay_hash TEXT,
    target_manifest_hash TEXT,
    UNIQUE(attempt_id, to_workflow_id)
);

-- TRIP plans, lanes and checks

CREATE TABLE trip_structured_plans (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    plan_hash TEXT NOT NULL,
    plan_json TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    profile_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    criteria_hash TEXT NOT NULL,
    verification_hash TEXT NOT NULL,
    ownership_hash TEXT NOT NULL,
    conformance_hash TEXT NOT NULL,
    explorer_decision_id TEXT,
    review_request_id TEXT,
    reviewed_at TEXT,
    approved_at TEXT,
    implementation_authorized_at TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(attempt_id, plan_hash)
);
CREATE INDEX trip_plan_attempt ON trip_structured_plans(attempt_id, created_at);

CREATE TABLE trip_explorer_decisions (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    stage TEXT NOT NULL,
    census_json TEXT NOT NULL,
    trigger TEXT NOT NULL,
    activated INTEGER NOT NULL,
    limits_json TEXT NOT NULL,
    role_generation_id TEXT REFERENCES role_generations(id),
    candidate_hash TEXT,
    outcome_json TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE trip_explorer_extensions (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    stage TEXT NOT NULL,
    justification TEXT NOT NULL,
    authorized_at TEXT NOT NULL,
    consumed_at TEXT
);

CREATE TABLE implementation_lanes (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    lane_key TEXT NOT NULL,
    owned_paths_json TEXT NOT NULL,
    shared_paths_json TEXT NOT NULL,
    protected_paths_json TEXT NOT NULL,
    dependencies_json TEXT NOT NULL,
    source_hashes_json TEXT NOT NULL,
    frozen_seams_hash TEXT NOT NULL,
    required INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL,
    admitted_by_generation_id TEXT REFERENCES role_generations(id),
    yielded_at TEXT,
    receipt_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(attempt_id, lane_key)
);
CREATE INDEX trip_lane_attempt_state ON implementation_lanes(attempt_id, state);

CREATE TABLE lane_generations (
    lane_id TEXT PRIMARY KEY REFERENCES implementation_lanes(id),
    effective_generation_id TEXT REFERENCES role_generations(id),
    pending_settings_revision INTEGER,
    updated_at TEXT NOT NULL
);

CREATE TABLE trip_integration_requests (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    capsule_json TEXT NOT NULL,
    requested_by_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    dispatched_at TEXT
);
CREATE INDEX trip_integration_attempt_state ON trip_integration_requests(attempt_id, state);

CREATE TABLE trip_integration_dispatch (
    request_id TEXT NOT NULL PRIMARY KEY REFERENCES trip_integration_requests(id),
    session_id TEXT UNIQUE REFERENCES sessions(id),
    role_generation_id TEXT REFERENCES role_generations(id),
    transcript_epoch TEXT,
    CHECK ((session_id IS NULL AND role_generation_id IS NULL AND transcript_epoch IS NULL)
        OR (session_id IS NOT NULL AND role_generation_id IS NOT NULL AND transcript_epoch IS NOT NULL))
);

CREATE TABLE trip_verification_checks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    config_revision_id TEXT NOT NULL REFERENCES trip_config_revisions(id),
    check_key TEXT NOT NULL,
    category TEXT NOT NULL,
    command_kind TEXT NOT NULL,
    executable TEXT,
    arguments_json TEXT,
    shell_command TEXT,
    cwd TEXT NOT NULL,
    timeout_seconds INTEGER NOT NULL,
    acceptance_rows_json TEXT NOT NULL,
    relevant_inputs_json TEXT NOT NULL,
    invalidation_json TEXT NOT NULL,
    original_text TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    UNIQUE(config_revision_id, check_key)
);
CREATE INDEX trip_checks_project ON trip_verification_checks(project_id, config_revision_id);

CREATE TABLE trip_selected_checks (
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    revision INTEGER NOT NULL,
    check_id TEXT NOT NULL REFERENCES trip_verification_checks(id),
    required INTEGER NOT NULL DEFAULT 1,
    selected_by_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    created_at TEXT NOT NULL,
    PRIMARY KEY(attempt_id, revision, check_id)
);
CREATE INDEX trip_selected_attempt ON trip_selected_checks(attempt_id, revision);

CREATE TABLE trip_check_authorizations (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    check_id TEXT NOT NULL REFERENCES trip_verification_checks(id),
    selected_revision INTEGER NOT NULL,
    exact_command_hash TEXT NOT NULL,
    scope_hash TEXT NOT NULL,
    decision TEXT NOT NULL,
    lifetime TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT,
    matching_rule_id TEXT REFERENCES trip_check_permission_rules(id)
);

CREATE TABLE trip_conformance_receipts (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    revision INTEGER NOT NULL,
    candidate_hash TEXT NOT NULL,
    config_hash TEXT NOT NULL,
    acceptance_json TEXT NOT NULL,
    ownership_json TEXT NOT NULL,
    documentation_json TEXT NOT NULL,
    test_policy_json TEXT NOT NULL,
    readability_json TEXT NOT NULL,
    submitted_by_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    created_at TEXT NOT NULL,
    UNIQUE(attempt_id, revision)
);

CREATE TABLE trip_check_permission_rules (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    source TEXT NOT NULL DEFAULT 'service_check',
    registered_root TEXT NOT NULL,
    repository_identity TEXT NOT NULL,
    executable_kind TEXT NOT NULL,
    executable_value TEXT NOT NULL,
    display_family TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    revoked_by TEXT,
    revoke_reason TEXT,
    last_used_at TEXT,
    use_count INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX trip_check_permission_rules_match
ON trip_check_permission_rules(project_id, repository_identity, executable_kind, executable_value, revoked_at);

-- Roles, sessions and supervision

CREATE TABLE role_settings (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    role TEXT NOT NULL,
    revision INTEGER NOT NULL,
    config_json TEXT NOT NULL,
    effective_generation_id TEXT REFERENCES role_generations(id),
    created_at TEXT NOT NULL,
    UNIQUE(task_id, role, revision)
);

CREATE TABLE role_generations (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role TEXT NOT NULL,
    provider TEXT NOT NULL,
    generation INTEGER NOT NULL,
    config_revision INTEGER NOT NULL,
    status TEXT NOT NULL,
    authority_generation TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    lane_id TEXT NOT NULL DEFAULT 'default',
    UNIQUE(attempt_id, role, generation)
);
CREATE INDEX role_generations_attempt_history ON role_generations(attempt_id,id);

CREATE TABLE role_credentials (
    id TEXT PRIMARY KEY,
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    token_hash TEXT NOT NULL UNIQUE,
    permissions_json TEXT NOT NULL,
    revoked_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE role_results (
    id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    outcome TEXT NOT NULL,
    summary TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT,
    UNIQUE(operation_id, role_generation_id)
);
CREATE INDEX role_results_session_generation ON role_results(session_id, role_generation_id, created_at);

CREATE TABLE role_result_supersessions (
    role_result_id TEXT PRIMARY KEY REFERENCES role_results(id),
    superseding_hook_event_id TEXT NOT NULL REFERENCES hook_events(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    native_session_id TEXT NOT NULL,
    transcript_epoch TEXT NOT NULL,
    resume_invocation_id TEXT NOT NULL REFERENCES resume_invocations(id),
    settings_revision INTEGER NOT NULL,
    superseded_rejection_event_id TEXT REFERENCES audit_events(id),
    audit_event_id TEXT NOT NULL REFERENCES audit_events(id),
    created_at TEXT NOT NULL
);
CREATE INDEX role_result_supersessions_hook
ON role_result_supersessions(superseding_hook_event_id);

CREATE TABLE launch_permits (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role TEXT NOT NULL,
    settings_revision INTEGER NOT NULL,
    switch_intent_id TEXT REFERENCES switch_intents(id),
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    consumed_at TEXT,
    validation_dispatch INTEGER NOT NULL DEFAULT 0,
    lane_id TEXT NOT NULL DEFAULT 'default',
    setup_permit_id TEXT,
    consumed_generation_id TEXT UNIQUE REFERENCES role_generations(id)
);
CREATE INDEX launch_permits_active ON launch_permits(attempt_id, role, state);

CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    role_generation_id TEXT REFERENCES role_generations(id),
    provider TEXT NOT NULL,
    validation_cell TEXT,
    status TEXT NOT NULL,
    launch_config_json TEXT NOT NULL,
    executable_version TEXT NOT NULL,
    native_session_id TEXT,
    native_identity_source TEXT,
    process_identity_json TEXT,
    transcript_epoch TEXT NOT NULL,
    transcript_last_sequence INTEGER NOT NULL DEFAULT 0,
    capture_state TEXT NOT NULL DEFAULT 'capturing',
    capture_error TEXT,
    hook_trust_state TEXT NOT NULL DEFAULT 'pending_observation',
    exit_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    native_identity_verified_at TEXT,
    readiness_state TEXT NOT NULL DEFAULT 'unknown',
    invocation_input_json TEXT,
    workflow_version TEXT NOT NULL DEFAULT 'trip-v1',
    workflow_hash TEXT NOT NULL DEFAULT '',
    prompt_hash TEXT NOT NULL DEFAULT '',
    launch_state TEXT NOT NULL DEFAULT 'reserved',
    launch_error TEXT,
    resume_count INTEGER NOT NULL DEFAULT 0,
    capability_key TEXT,
    capability_identity_json TEXT,
    recovery_root_pid INTEGER,
    recovery_process_group_id INTEGER,
    desired_running INTEGER NOT NULL DEFAULT 0,
    launch_boot_identity TEXT,
    recovery_anchor_json TEXT,
    initial_hook_event_boundary_rowid INTEGER NOT NULL DEFAULT 0,
    lane_id TEXT NOT NULL DEFAULT 'default',
    setup_permit_id TEXT,
    interrupt_requested_at TEXT,
    provider_validation_invocation_id TEXT REFERENCES provider_validation_invocations(id),
    schedule_occurrence_id TEXT REFERENCES recipe_schedule_fires(id),
    schedule_authorization_id TEXT REFERENCES recipe_schedule_authorizations(id),
    first_use_id TEXT REFERENCES first_use_bindings(id),
    CHECK(first_use_id IS NULL OR (role_generation_id IS NOT NULL AND capability_key IS NOT NULL
        AND capability_identity_json IS NOT NULL AND validation_cell IS NULL AND setup_permit_id IS NULL)),
    CHECK((role_generation_id IS NOT NULL)+(provider_validation_invocation_id IS NOT NULL)=1)
);
CREATE TRIGGER sessions_first_use_insert BEFORE INSERT ON sessions
WHEN NEW.first_use_id IS NOT NULL AND NOT EXISTS(
    SELECT 1 FROM first_use_bindings b JOIN role_generations g ON g.id=NEW.role_generation_id
    JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
    WHERE b.id=NEW.first_use_id AND b.capability_key=NEW.capability_key AND b.role=g.role
      AND b.provider=NEW.provider AND b.executable_version=NEW.executable_version
      AND b.project_id=t.project_id AND (b.task_id IS NULL OR (b.task_id=t.id
        AND json_extract(b.preflight_json,'$.settings_revision')=g.config_revision))
      AND b.invalidated_at IS NULL)
BEGIN SELECT RAISE(ABORT,'session first-use binding does not match its generation'); END;
CREATE TRIGGER sessions_first_use_immutable BEFORE UPDATE OF first_use_id,role_generation_id,capability_key ON sessions
WHEN OLD.first_use_id IS NOT NEW.first_use_id OR (OLD.first_use_id IS NOT NULL AND
    (OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.capability_key IS NOT NEW.capability_key))
BEGIN SELECT RAISE(ABORT,'session first-use binding is immutable'); END;
CREATE INDEX sessions_launch_state_idx ON sessions(status,launch_state);
CREATE INDEX sessions_interrupt_requested_deadline ON sessions(status,interrupt_requested_at)
    WHERE status='interrupt_requested' AND interrupt_requested_at IS NOT NULL;
CREATE UNIQUE INDEX sessions_one_per_validation_invocation ON sessions(provider_validation_invocation_id)
    WHERE provider_validation_invocation_id IS NOT NULL;
CREATE INDEX sessions_schedule_occurrence ON sessions(schedule_occurrence_id) WHERE schedule_occurrence_id IS NOT NULL;
CREATE INDEX sessions_role_generation ON sessions(role_generation_id);

CREATE TABLE hook_events (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    provider TEXT NOT NULL,
    event_name TEXT NOT NULL,
    native_session_id TEXT,
    payload_json TEXT NOT NULL,
    peer_pid INTEGER NOT NULL,
    peer_process_group_id INTEGER NOT NULL,
    peer_start_marker TEXT NOT NULL,
    provenance_state TEXT NOT NULL,
    received_at TEXT NOT NULL
);
CREATE INDEX hook_events_session_order ON hook_events(session_id, received_at);
CREATE INDEX hook_events_session_event ON hook_events(session_id,event_name);

CREATE TABLE session_processes (
    session_id TEXT NOT NULL REFERENCES sessions(id),
    pid INTEGER NOT NULL,
    native_start_marker TEXT NOT NULL,
    process_group_id INTEGER NOT NULL,
    parent_pid INTEGER,
    last_seen_at TEXT NOT NULL,
    PRIMARY KEY(session_id, pid, native_start_marker)
);
CREATE INDEX session_processes_session ON session_processes(session_id, last_seen_at);

CREATE TABLE resume_invocations (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    resume_ordinal INTEGER NOT NULL,
    transcript_epoch TEXT NOT NULL UNIQUE,
    launch_config_json TEXT NOT NULL,
    capability_key TEXT NOT NULL,
    capability_identity_json TEXT NOT NULL,
    state TEXT NOT NULL,
    process_identity_json TEXT,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    prior_exit_json TEXT,
    prior_transcript_epoch TEXT,
    prior_launch_boot_identity TEXT,
    prior_recovery_anchor_json TEXT,
    prior_recovery_root_pid INTEGER,
    prior_recovery_process_group_id INTEGER,
    hook_event_boundary_rowid INTEGER,
    schedule_occurrence_id TEXT REFERENCES recipe_schedule_fires(id),
    schedule_authorization_id TEXT REFERENCES recipe_schedule_authorizations(id),
    UNIQUE(session_id, resume_ordinal)
);
CREATE INDEX resume_invocations_session
ON resume_invocations(session_id, resume_ordinal);
CREATE INDEX resume_invocations_schedule_occurrence ON resume_invocations(schedule_occurrence_id) WHERE schedule_occurrence_id IS NOT NULL;

CREATE TABLE input_leases (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id),
    lease_id_hash TEXT NOT NULL,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    role_generation_id TEXT NOT NULL,
    process_identity_json TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    revoked_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE guidance_messages (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    body TEXT NOT NULL,
    state TEXT NOT NULL,
    reason TEXT,
    created_at TEXT NOT NULL,
    acknowledged_at TEXT,
    written_at TEXT,
    submitted_at TEXT,
    delivery_session_id TEXT REFERENCES sessions(id),
    delivery_transcript_epoch TEXT,
    delivery_resume_invocation_id TEXT REFERENCES resume_invocations(id),
    submitted_text TEXT,
    submitted_digest TEXT,
    message_revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX guidance_generation_state ON guidance_messages(role_generation_id, state, created_at);
CREATE INDEX guidance_delivery_identity
ON guidance_messages(
    role_generation_id,
    delivery_session_id,
    delivery_transcript_epoch,
    delivery_resume_invocation_id,
    state
);

CREATE TABLE switch_intents (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role TEXT NOT NULL,
    old_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    requested_settings_revision INTEGER NOT NULL,
    checkpoint_snapshot_id TEXT REFERENCES snapshots(id),
    handoff_json TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    operation_id TEXT,
    expected_task_version INTEGER,
    config_json TEXT NOT NULL DEFAULT '{}',
    authority_fence TEXT,
    profile_binding_hash TEXT CHECK(profile_binding_hash IS NULL OR length(profile_binding_hash)=64),
    new_generation_id TEXT REFERENCES role_generations(id)
);
CREATE INDEX switch_intents_new_generation_idx
ON switch_intents(new_generation_id)
WHERE new_generation_id IS NOT NULL;

CREATE TABLE cmux_attachment_routes (
    id TEXT PRIMARY KEY,
    service_boot_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    transcript_epoch TEXT NOT NULL,
    process_identity_json TEXT NOT NULL,
    attachment_mode TEXT NOT NULL,
    workspace_id TEXT,
    surface_id TEXT,
    surface_state TEXT NOT NULL,
    attachment_state TEXT NOT NULL,
    resume_state TEXT NOT NULL,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(attachment_mode IN ('watch','control')),
    CHECK(surface_state IN ('opening','open','failed','unknown')),
    CHECK(attachment_state IN ('pending','live','ended','failed')),
    CHECK(resume_state IN ('pending','attachment_only','unavailable'))
);
CREATE INDEX cmux_attachment_routes_binding
ON cmux_attachment_routes(
    service_boot_id,
    session_id,
    role_generation_id,
    transcript_epoch,
    attachment_mode,
    created_at
);

CREATE TABLE cmux_task_workspaces (
    id TEXT PRIMARY KEY,
    service_boot_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    generation INTEGER NOT NULL CHECK(generation > 0),
    workspace_id TEXT,
    opening_surface_id TEXT,
    state TEXT NOT NULL,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(state IN ('opening','open','unknown','lost','retired','failed')),
    UNIQUE(service_boot_id, task_id, generation)
);
CREATE UNIQUE INDEX cmux_task_workspaces_current
ON cmux_task_workspaces(service_boot_id, task_id)
WHERE state IN ('opening','open','unknown');
CREATE INDEX cmux_task_workspaces_task_history
ON cmux_task_workspaces(task_id, created_at DESC);

CREATE TABLE cmux_session_surfaces (
    id TEXT PRIMARY KEY,
    task_workspace_id TEXT NOT NULL REFERENCES cmux_task_workspaces(id),
    service_boot_id TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    transcript_epoch TEXT NOT NULL,
    process_identity_json TEXT NOT NULL,
    binding_revision INTEGER NOT NULL CHECK(binding_revision > 0),
    workspace_id TEXT,
    surface_id TEXT,
    surface_state TEXT NOT NULL,
    attachment_state TEXT NOT NULL,
    desired_input_state TEXT NOT NULL,
    actual_input_state TEXT NOT NULL,
    control_revision INTEGER NOT NULL DEFAULT 0 CHECK(control_revision >= 0),
    applied_revision INTEGER NOT NULL DEFAULT 0 CHECK(applied_revision >= 0),
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(surface_state IN ('opening','open','unknown','lost','retired','failed')),
    CHECK(attachment_state IN ('pending','live','ended','failed')),
    CHECK(desired_input_state IN ('view_only','control')),
    CHECK(actual_input_state IN ('view_only','control','blocked','lost')),
    CHECK(applied_revision <= control_revision)
);
CREATE UNIQUE INDEX cmux_session_surfaces_current_binding
ON cmux_session_surfaces(
    service_boot_id, session_id, role_generation_id, transcript_epoch,
    process_identity_json
)
WHERE (surface_state IN ('opening','open')
       AND attachment_state IN ('pending','live'))
   OR surface_state='unknown';
CREATE INDEX cmux_session_surfaces_workspace
ON cmux_session_surfaces(task_workspace_id, created_at DESC);
CREATE INDEX cmux_session_surfaces_session
ON cmux_session_surfaces(session_id, binding_revision DESC, created_at DESC);

-- Task access and permission decisions

CREATE TABLE task_access_grants (
    id TEXT PRIMARY KEY NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    ready_version INTEGER NOT NULL,
    reserved_attempt TEXT NOT NULL UNIQUE,
    attempt_id TEXT UNIQUE REFERENCES attempts(id),
    folder TEXT NOT NULL,
    scope_hash TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('queued','active','revoked','expired')),
    created_at TEXT NOT NULL,
    CHECK(attempt_id IS NULL OR attempt_id = reserved_attempt)
);
CREATE UNIQUE INDEX one_current_task_grant ON task_access_grants(task_id)
    WHERE state IN ('queued','active');

CREATE TABLE permission_requests (
    id TEXT PRIMARY KEY,
    hook_invocation_nonce TEXT NOT NULL UNIQUE,
    connection_nonce TEXT NOT NULL,
    provider TEXT NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    role TEXT NOT NULL,
    service_boot_id TEXT NOT NULL,
    native_session_id TEXT NOT NULL,
    cwd TEXT NOT NULL,
    policy_fingerprint TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    input_digest TEXT NOT NULL,
    input_json TEXT NOT NULL,
    requested_access_json TEXT,
    reason TEXT,
    command_display TEXT,
    family_json TEXT,
    family_unavailable_reason TEXT,
    created_at TEXT NOT NULL,
    deadline_at TEXT NOT NULL,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    decision_kind TEXT,
    decision_actor TEXT,
    decision_reason TEXT,
    matching_rule_id TEXT,
    decided_at TEXT,
    delivery_state TEXT NOT NULL DEFAULT 'not_reserved',
    delivery_reserved_at TEXT,
    reserved_behavior TEXT,
    delivered_at TEXT,
    delivery_unknown_at TEXT,
    delivery_reason TEXT,
    consumed_at TEXT,
    updated_at TEXT NOT NULL
);
CREATE INDEX permission_requests_pending
ON permission_requests(state, deadline_at, created_at);
CREATE INDEX permission_requests_session
ON permission_requests(session_id, role_generation_id, created_at);
CREATE INDEX permission_requests_delivery
ON permission_requests(delivery_state, service_boot_id, updated_at);
CREATE INDEX permission_requests_pending_session
ON permission_requests(state,session_id) WHERE state='pending';

CREATE TABLE permission_rules (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    project_id TEXT NOT NULL REFERENCES projects(id),
    role TEXT NOT NULL,
    lifetime TEXT NOT NULL,
    session_id TEXT REFERENCES sessions(id),
    role_generation_id TEXT REFERENCES role_generations(id),
    native_session_id TEXT,
    registered_root TEXT NOT NULL,
    repository_identity TEXT NOT NULL,
    worktree_path TEXT,
    executable_kind TEXT NOT NULL,
    executable_value TEXT NOT NULL,
    display_family TEXT NOT NULL,
    policy_fingerprint TEXT NOT NULL,
    created_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    revoked_by TEXT,
    revoke_reason TEXT,
    last_used_at TEXT,
    use_count INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX permission_rules_match
ON permission_rules(project_id, provider, role, policy_fingerprint, revoked_at);
CREATE INDEX permission_rules_session
ON permission_rules(session_id, role_generation_id, native_session_id)
WHERE lifetime = 'session';

CREATE TABLE permission_request_hooks (
    permission_request_id TEXT PRIMARY KEY REFERENCES permission_requests(id),
    hook_event_id TEXT NOT NULL UNIQUE REFERENCES hook_events(id),
    created_at TEXT NOT NULL
);

CREATE TABLE permission_native_resolutions (
    permission_request_id TEXT PRIMARY KEY
        REFERENCES permission_request_hooks(permission_request_id),
    resolution_kind TEXT NOT NULL
        CHECK(resolution_kind IN ('tool_finished','tool_failed','native_denied')),
    request_hook_event_id TEXT NOT NULL REFERENCES hook_events(id),
    pre_tool_hook_event_id TEXT NOT NULL REFERENCES hook_events(id),
    resolving_hook_event_id TEXT NOT NULL UNIQUE REFERENCES hook_events(id),
    tool_use_id TEXT NOT NULL CHECK(length(trim(tool_use_id)) > 0),
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    native_session_id TEXT NOT NULL,
    transcript_epoch TEXT NOT NULL,
    resume_invocation_id TEXT REFERENCES resume_invocations(id),
    settings_revision INTEGER NOT NULL,
    observed_at TEXT NOT NULL
);

-- Reviews, rework and project checks

CREATE TABLE reviews (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    candidate_hash TEXT NOT NULL,
    review_kind TEXT NOT NULL,
    status TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE review_budgets (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    review_kind TEXT NOT NULL,
    initial_allowance INTEGER NOT NULL,
    extension_allowance INTEGER NOT NULL DEFAULT 0,
    spent INTEGER NOT NULL DEFAULT 0,
    version INTEGER NOT NULL DEFAULT 1,
    UNIQUE(attempt_id, review_kind)
);

CREATE TABLE review_requests (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    review_kind TEXT NOT NULL,
    candidate_hash TEXT NOT NULL,
    role_generation_id TEXT REFERENCES role_generations(id),
    prompt_hash TEXT NOT NULL,
    handoff_hash TEXT NOT NULL,
    delivery_state TEXT NOT NULL,
    verdict TEXT,
    feedback TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    session_id TEXT REFERENCES sessions(id),
    settings_revision INTEGER,
    budget_spent_at TEXT,
    ambiguity_state TEXT NOT NULL DEFAULT 'none',
    resume_count INTEGER NOT NULL DEFAULT 0,
    operation_key TEXT,
    prompt_text TEXT,
    handoff_json TEXT,
    review_scope_hash TEXT,
    replacement_of TEXT UNIQUE REFERENCES review_requests(id),
    replacement_operation TEXT UNIQUE,
    CHECK((replacement_of IS NULL)=(replacement_operation IS NULL)),
    CHECK(replacement_of IS NULL OR (replacement_of!=id AND review_scope_hash IS NOT NULL
        AND review_kind IN ('code','final')))
);
CREATE INDEX reviews_attempt_kind ON review_requests(attempt_id, review_kind, created_at);
CREATE UNIQUE INDEX one_active_review_request
ON review_requests(attempt_id, review_kind)
WHERE delivery_state IN ('reserved','launching','delivered','ambiguous');

CREATE TABLE rework_intents (
    id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    parent_attempt_id TEXT NOT NULL REFERENCES attempts(id),
    new_attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    feedback TEXT NOT NULL,
    carry_plan_approval INTEGER NOT NULL,
    scope_hash TEXT NOT NULL,
    configuration_hash TEXT NOT NULL,
    state TEXT NOT NULL,
    result_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX rework_intents_state ON rework_intents(state, created_at);

CREATE TABLE final_repair_rechecks (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    provenance_kind TEXT NOT NULL
        CHECK(provenance_kind IN ('normal_final_request_changes','historical_sixth_review_recovery')),
    operation_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    authorized_task_version INTEGER NOT NULL,
    plan_hash TEXT NOT NULL,
    configuration_hash TEXT,
    approved_code_request_id TEXT NOT NULL REFERENCES review_requests(id),
    prior_candidate_hash TEXT NOT NULL,
    final_request_id TEXT NOT NULL REFERENCES review_requests(id),
    final_result_id TEXT UNIQUE REFERENCES role_results(id),
    rejected_code_request_id TEXT UNIQUE REFERENCES review_requests(id),
    rejected_code_result_id TEXT UNIQUE REFERENCES role_results(id),
    reviewer_generation_id TEXT NOT NULL REFERENCES role_generations(id),
    reviewer_session_id TEXT NOT NULL REFERENCES sessions(id),
    reviewer_settings_revision INTEGER NOT NULL,
    reviewer_profile_hash TEXT NOT NULL,
    detail_json TEXT NOT NULL CHECK(json_valid(detail_json)),
    state TEXT NOT NULL CHECK(state IN ('authorized','reserved','spent','approved','closed')),
    candidate_hash TEXT,
    candidate_snapshot_id TEXT REFERENCES snapshots(id),
    review_request_id TEXT UNIQUE REFERENCES review_requests(id),
    spent_at TEXT,
    verdict TEXT CHECK(verdict IS NULL OR verdict IN ('approved','request_changes','needs_rework')),
    closed_reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(provenance_kind!='normal_final_request_changes'
        OR (final_result_id IS NOT NULL
          AND rejected_code_request_id IS NULL AND rejected_code_result_id IS NULL)),
    CHECK(provenance_kind!='historical_sixth_review_recovery'
        OR (rejected_code_request_id IS NOT NULL AND rejected_code_result_id IS NOT NULL)),
    CHECK((state='authorized') = (review_request_id IS NULL)),
    CHECK((review_request_id IS NULL) = (candidate_hash IS NULL)),
    CHECK((review_request_id IS NULL) = (candidate_snapshot_id IS NULL)),
    CHECK((spent_at IS NULL) = (state IN ('authorized','reserved'))),
    CHECK((state='approved') = (verdict IS 'approved')),
    CHECK((state='closed') = (closed_reason IS NOT NULL))
);

CREATE TABLE check_suites (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    executable TEXT NOT NULL,
    arguments_json TEXT NOT NULL,
    timeout_seconds INTEGER NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    version INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(project_id, name)
);

CREATE TABLE check_runs (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    candidate_hash TEXT NOT NULL,
    executable TEXT NOT NULL,
    arguments_json TEXT NOT NULL,
    cwd TEXT NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    finished_at TEXT,
    suite_name TEXT NOT NULL DEFAULT '',
    check_suite_version INTEGER NOT NULL DEFAULT 1,
    launch_state TEXT NOT NULL DEFAULT 'not_started',
    launch_error TEXT,
    recovery_root_pid INTEGER,
    recovery_process_group_id INTEGER,
    launch_boot_identity TEXT,
    recovery_anchor_json TEXT,
    check_id TEXT,
    selected_check_revision INTEGER,
    inputs_hash TEXT,
    acceptance_coverage_json TEXT NOT NULL DEFAULT '[]',
    elapsed_millis INTEGER,
    freshness_state TEXT NOT NULL DEFAULT 'unknown'
);

CREATE TABLE check_processes (
    check_id TEXT NOT NULL REFERENCES check_runs(id),
    pid INTEGER NOT NULL,
    native_start_marker TEXT NOT NULL,
    process_group_id INTEGER NOT NULL,
    parent_pid INTEGER,
    last_seen_at TEXT NOT NULL,
    PRIMARY KEY(check_id, pid, native_start_marker)
);

-- Single agent reviews and checks

CREATE TABLE single_agent_review_budgets (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    root_attempt_id TEXT NOT NULL UNIQUE REFERENCES workflow_run_bindings(attempt_id),
    repair_attempt_id TEXT UNIQUE REFERENCES attempts(id),
    created_at TEXT NOT NULL
);

CREATE TABLE single_agent_review_deliveries (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES single_agent_review_budgets(task_id),
    root_attempt_id TEXT NOT NULL REFERENCES single_agent_review_budgets(root_attempt_id),
    attempt_id TEXT NOT NULL REFERENCES workflow_run_bindings(attempt_id),
    ordinal INTEGER NOT NULL CHECK(ordinal IN (1,2)),
    result_binding_id TEXT NOT NULL UNIQUE REFERENCES workflow_result_bindings(id),
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    candidate_hash TEXT NOT NULL,
    definition_hash TEXT NOT NULL,
    profile_binding_hash TEXT NOT NULL,
    reviewer_profile_revision_id TEXT NOT NULL REFERENCES agent_profile_revisions(id),
    reviewer_profile_hash TEXT NOT NULL,
    selected_check_revision INTEGER NOT NULL,
    check_receipts_json TEXT NOT NULL CHECK(json_valid(check_receipts_json)),
    materialization_path TEXT NOT NULL UNIQUE,
    materialization_identity TEXT,
    role_generation_id TEXT UNIQUE REFERENCES role_generations(id),
    session_id TEXT UNIQUE REFERENCES sessions(id),
    credential_id TEXT UNIQUE REFERENCES role_credentials(id),
    transcript_epoch TEXT,
    state TEXT NOT NULL CHECK(state IN ('reserved','materializing','ready','launched','finished','abandoned')),
    reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(root_attempt_id,ordinal),
    CHECK(state NOT IN ('ready','launched','finished') OR materialization_identity IS NOT NULL),
    CHECK(state NOT IN ('launched','finished') OR (role_generation_id IS NOT NULL AND session_id IS NOT NULL AND credential_id IS NOT NULL AND transcript_epoch IS NOT NULL))
);
CREATE INDEX single_agent_review_deliveries_state ON single_agent_review_deliveries(state,attempt_id);

CREATE TABLE single_agent_review_results (
    delivery_id TEXT PRIMARY KEY REFERENCES single_agent_review_deliveries(id),
    role_result_id TEXT NOT NULL UNIQUE REFERENCES role_results(id),
    operation_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK(verdict IN ('approved','changes_requested','needs_rework')),
    summary TEXT NOT NULL,
    findings_json TEXT NOT NULL CHECK(json_valid(findings_json) AND json_type(findings_json)='array'),
    created_at TEXT NOT NULL
);

CREATE TABLE single_agent_repair_receipts (
    root_attempt_id TEXT PRIMARY KEY REFERENCES single_agent_review_budgets(root_attempt_id),
    delivery_id TEXT NOT NULL UNIQUE REFERENCES single_agent_review_results(delivery_id),
    result_binding_id TEXT NOT NULL UNIQUE REFERENCES workflow_result_bindings(id),
    snapshot_id TEXT NOT NULL REFERENCES snapshots(id),
    candidate_hash TEXT NOT NULL,
    child_attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    rework_intent_id TEXT NOT NULL UNIQUE REFERENCES rework_intents(id),
    created_at TEXT NOT NULL
);

CREATE TABLE single_agent_admission_challenges (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    admission_id TEXT NOT NULL REFERENCES profile_admissions(id),
    purpose TEXT NOT NULL CHECK(purpose IN ('repository_reader','repository_reviewer')),
    nonce TEXT NOT NULL UNIQUE,
    answer_hash TEXT NOT NULL,
    first_session_id TEXT REFERENCES sessions(id),
    first_native_session_id TEXT,
    first_result_id TEXT REFERENCES role_results(id),
    final_result_id TEXT REFERENCES role_results(id),
    state TEXT NOT NULL CHECK(state IN ('prepared','first_reported','challenge_removed','complete')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- Recipes and schedules

CREATE TABLE task_recipes (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    current_revision INTEGER NOT NULL CHECK(current_revision >= 1),
    version INTEGER NOT NULL CHECK(version >= 1),
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(project_id, name)
);

CREATE TABLE task_recipe_revisions (
    id TEXT PRIMARY KEY,
    recipe_id TEXT NOT NULL REFERENCES task_recipes(id),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    acceptance_criteria_json TEXT NOT NULL CHECK(json_valid(acceptance_criteria_json) AND json_type(acceptance_criteria_json)='array'),
    priority INTEGER NOT NULL,
    profile_revision_id TEXT REFERENCES project_profile_set_revisions(id),
    required_check_ids_json TEXT NOT NULL CHECK(json_valid(required_check_ids_json) AND json_type(required_check_ids_json)='array'),
    config_revision_id TEXT REFERENCES trip_config_revisions(id),
    configuration_hash TEXT NOT NULL,
    workflow_version TEXT NOT NULL,
    workflow_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    family TEXT NOT NULL DEFAULT 'trip' CHECK(family IN ('trip','single_agent')),
    preset TEXT NOT NULL DEFAULT 'single_agent' CHECK(preset IN ('single_agent','repository_research','build_and_review')),
    definition_id TEXT REFERENCES workflow_definitions(id),
    execution_config_revision_id TEXT REFERENCES execution_config_revisions(id),
    primary_profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    primary_profile_hash TEXT,
    reviewer_profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    reviewer_profile_hash TEXT,
    UNIQUE(recipe_id,revision),
    CHECK((family='trip' AND profile_revision_id IS NOT NULL AND config_revision_id IS NOT NULL
          AND definition_id IS NULL AND execution_config_revision_id IS NULL AND primary_profile_revision_id IS NULL
          AND primary_profile_hash IS NULL AND reviewer_profile_revision_id IS NULL AND reviewer_profile_hash IS NULL AND preset='single_agent')
        OR (family='single_agent' AND profile_revision_id IS NULL AND config_revision_id IS NULL
          AND definition_id IS NOT NULL AND execution_config_revision_id IS NOT NULL AND primary_profile_revision_id IS NOT NULL
          AND primary_profile_hash IS NOT NULL
          AND ((preset='build_and_review' AND reviewer_profile_revision_id IS NOT NULL AND reviewer_profile_hash IS NOT NULL)
            OR (preset!='build_and_review' AND reviewer_profile_revision_id IS NULL AND reviewer_profile_hash IS NULL)))),
    CHECK(preset!='repository_research' OR required_check_ids_json='[]')
);

CREATE TABLE recipe_starting_branches (
    revision_id TEXT PRIMARY KEY REFERENCES task_recipe_revisions(id),
    branch TEXT,
    selected_tip TEXT
);

CREATE TABLE task_recipe_bindings (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    project_id TEXT NOT NULL REFERENCES projects(id),
    recipe_revision_id TEXT NOT NULL REFERENCES task_recipe_revisions(id),
    profile_revision_id TEXT REFERENCES project_profile_set_revisions(id),
    required_check_ids_json TEXT NOT NULL CHECK(json_valid(required_check_ids_json) AND json_type(required_check_ids_json)='array'),
    config_revision_id TEXT REFERENCES trip_config_revisions(id),
    configuration_hash TEXT NOT NULL,
    workflow_version TEXT NOT NULL,
    workflow_hash TEXT NOT NULL,
    schedule_id TEXT REFERENCES recipe_schedules(id),
    scheduled_for_utc TEXT,
    created_at TEXT NOT NULL,
    family TEXT NOT NULL DEFAULT 'trip' CHECK(family IN ('trip','single_agent')),
    preset TEXT NOT NULL DEFAULT 'single_agent' CHECK(preset IN ('single_agent','repository_research','build_and_review')),
    definition_id TEXT REFERENCES workflow_definitions(id),
    execution_config_revision_id TEXT REFERENCES execution_config_revisions(id),
    primary_profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    primary_profile_hash TEXT,
    reviewer_profile_revision_id TEXT REFERENCES agent_profile_revisions(id),
    reviewer_profile_hash TEXT,
    CHECK((schedule_id IS NULL) = (scheduled_for_utc IS NULL)),
    CHECK((family='trip' AND profile_revision_id IS NOT NULL AND config_revision_id IS NOT NULL
          AND definition_id IS NULL AND execution_config_revision_id IS NULL AND primary_profile_revision_id IS NULL
          AND primary_profile_hash IS NULL AND reviewer_profile_revision_id IS NULL AND reviewer_profile_hash IS NULL AND preset='single_agent')
        OR (family='single_agent' AND profile_revision_id IS NULL AND config_revision_id IS NULL
          AND definition_id IS NOT NULL AND execution_config_revision_id IS NOT NULL AND primary_profile_revision_id IS NOT NULL
          AND primary_profile_hash IS NOT NULL
          AND ((preset='build_and_review' AND reviewer_profile_revision_id IS NOT NULL AND reviewer_profile_hash IS NOT NULL)
            OR (preset!='build_and_review' AND reviewer_profile_revision_id IS NULL AND reviewer_profile_hash IS NULL)))),
    CHECK(preset!='repository_research' OR required_check_ids_json='[]')
);

CREATE TABLE recipe_schedule_authorizations (
    id TEXT PRIMARY KEY NOT NULL,
    project_id TEXT NOT NULL,
    schedule_id TEXT NOT NULL,
    recipe_revision_id TEXT NOT NULL REFERENCES task_recipe_revisions(id),
    scope_json TEXT NOT NULL CHECK(json_valid(scope_json) AND json_type(scope_json)='object'),
    scope_hash TEXT NOT NULL CHECK(length(scope_hash)=64 AND scope_hash NOT GLOB '*[^0-9a-f]*'),
    max_occurrences INTEGER NOT NULL CHECK(typeof(max_occurrences)='integer' AND max_occurrences BETWEEN 1 AND 100),
    max_invocations_per_occurrence INTEGER NOT NULL CHECK(typeof(max_invocations_per_occurrence)='integer' AND max_invocations_per_occurrence BETWEEN 1 AND 8),
    max_runtime_seconds INTEGER NOT NULL CHECK(typeof(max_runtime_seconds)='integer' AND max_runtime_seconds BETWEEN 60 AND 3600),
    start_window_seconds INTEGER NOT NULL CHECK(typeof(start_window_seconds)='integer' AND start_window_seconds BETWEEN 1 AND 3600),
    created_by TEXT NOT NULL CHECK(length(trim(created_by))>0),
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    revoked_by TEXT,
    revocation_reason TEXT,
    restore_invalidated_at TEXT,
    UNIQUE(schedule_id,id),
    FOREIGN KEY(project_id,schedule_id) REFERENCES recipe_schedules(project_id,id),
    CHECK((revoked_at IS NULL AND revoked_by IS NULL AND revocation_reason IS NULL)
        OR (revoked_at IS NOT NULL AND revoked_by IS NOT NULL AND length(trim(revoked_by))>0
            AND revocation_reason IS NOT NULL AND length(trim(revocation_reason))>0))
);

CREATE TABLE recipe_schedules (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    recipe_revision_id TEXT NOT NULL REFERENCES task_recipe_revisions(id),
    cadence TEXT NOT NULL CHECK(cadence IN ('daily','weekly')),
    anchor_utc TEXT NOT NULL,
    next_fire_utc TEXT,
    paused INTEGER NOT NULL CHECK(paused IN (0,1)),
    version INTEGER NOT NULL CHECK(version >= 1),
    archived_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'create_draft'
        CHECK(mode IN ('create_draft','run_authorized_research','run_authorized_recipe')),
    active_authorization_id TEXT REFERENCES recipe_schedule_authorizations(id),
    UNIQUE(project_id, name),
    CHECK(paused=0 OR next_fire_utc IS NULL)
);
CREATE UNIQUE INDEX recipe_schedules_project_identity ON recipe_schedules(project_id,id);

CREATE TABLE recipe_schedule_fires (
    schedule_id TEXT NOT NULL REFERENCES recipe_schedules(id),
    scheduled_for_utc TEXT NOT NULL,
    recipe_revision_id TEXT NOT NULL REFERENCES task_recipe_revisions(id),
    outcome TEXT NOT NULL CHECK(outcome IN ('task_created','skipped_ineligible','missed',
        'waiting','held','reserved','running','stop_requested','review_ready','finished','recovery_required')),
    task_id TEXT REFERENCES tasks(id),
    reason TEXT,
    missed_first_utc TEXT,
    missed_last_utc TEXT,
    missed_count INTEGER NOT NULL DEFAULT 0 CHECK(missed_count >= 0),
    created_at TEXT NOT NULL,
    id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    authorization_id TEXT,
    attempt_id TEXT UNIQUE REFERENCES attempts(id),
    allowance_reserved INTEGER NOT NULL DEFAULT 0 CHECK(allowance_reserved IN (0,1)),
    invocations_spent INTEGER NOT NULL DEFAULT 0 CHECK(typeof(invocations_spent)='integer' AND invocations_spent BETWEEN 0 AND 8),
    first_reserved_at TEXT,
    runtime_deadline_utc TEXT,
    last_observed_wall_utc TEXT,
    stop_requested_at TEXT,
    stop_reason TEXT,
    stop_session_id TEXT REFERENCES sessions(id),
    stop_resume_invocation_id TEXT REFERENCES resume_invocations(id),
    stop_transcript_epoch TEXT,
    stop_process_identity_json TEXT CHECK(stop_process_identity_json IS NULL OR
        (json_valid(stop_process_identity_json) AND json_type(stop_process_identity_json)='object')),
    PRIMARY KEY(schedule_id,scheduled_for_utc),
    FOREIGN KEY(schedule_id,authorization_id) REFERENCES recipe_schedule_authorizations(schedule_id,id),
    CHECK(authorization_id IS NOT NULL OR outcome NOT IN ('task_created','skipped_ineligible','missed')
        OR ((outcome='task_created') = (task_id IS NOT NULL))),
    CHECK(authorization_id IS NOT NULL OR
        (outcome IN ('task_created','skipped_ineligible','missed') AND attempt_id IS NULL
         AND allowance_reserved=0 AND invocations_spent=0 AND first_reserved_at IS NULL
         AND runtime_deadline_utc IS NULL AND last_observed_wall_utc IS NULL AND stop_requested_at IS NULL)),
    CHECK(outcome NOT IN ('task_created','skipped_ineligible') OR authorization_id IS NULL),
    CHECK(task_id IS NULL OR authorization_id IS NULL OR allowance_reserved=1),
    CHECK(attempt_id IS NULL OR (task_id IS NOT NULL AND authorization_id IS NOT NULL)),
    CHECK(outcome NOT IN ('waiting','reserved','running','review_ready','finished')
        OR (task_id IS NOT NULL AND allowance_reserved=1)),
    CHECK(outcome NOT IN ('reserved','running','review_ready')
        OR (attempt_id IS NOT NULL AND invocations_spent>0)),
    CHECK((first_reserved_at IS NULL) = (runtime_deadline_utc IS NULL)),
    CHECK((invocations_spent=0) = (first_reserved_at IS NULL)),
    CHECK(first_reserved_at IS NULL OR (allowance_reserved=1 AND attempt_id IS NOT NULL
        AND julianday(first_reserved_at) IS NOT NULL AND julianday(runtime_deadline_utc) IS NOT NULL
        AND julianday(runtime_deadline_utc)>julianday(first_reserved_at))),
    CHECK((stop_requested_at IS NULL) = (stop_reason IS NULL)),
    CHECK(stop_requested_at IS NULL OR (authorization_id IS NOT NULL AND allowance_reserved=1)),
    CHECK(outcome!='stop_requested' OR stop_requested_at IS NOT NULL),
    CHECK((stop_session_id IS NULL) = (stop_transcript_epoch IS NULL)),
    CHECK(stop_session_id IS NULL OR stop_requested_at IS NOT NULL),
    CHECK(stop_resume_invocation_id IS NULL OR stop_session_id IS NOT NULL),
    CHECK(stop_process_identity_json IS NULL OR stop_session_id IS NOT NULL)
);
CREATE UNIQUE INDEX recipe_schedule_fires_authorized_task ON recipe_schedule_fires(task_id)
    WHERE authorization_id IS NOT NULL AND task_id IS NOT NULL;
CREATE INDEX recipe_schedule_fires_authorization ON recipe_schedule_fires(authorization_id,allowance_reserved);
CREATE INDEX recipe_schedule_fires_pending ON recipe_schedule_fires(outcome,runtime_deadline_utc)
    WHERE authorization_id IS NOT NULL;
CREATE UNIQUE INDEX recipe_schedule_fires_one_execution_fence ON recipe_schedule_fires(schedule_id)
    WHERE authorization_id IS NOT NULL AND outcome IN ('reserved','running','stop_requested','recovery_required');

CREATE TABLE recipe_schedule_stop_targets (
    id TEXT PRIMARY KEY NOT NULL,
    occurrence_id TEXT NOT NULL REFERENCES recipe_schedule_fires(id),
    authorization_id TEXT NOT NULL REFERENCES recipe_schedule_authorizations(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    target_kind TEXT NOT NULL CHECK(target_kind IN ('session','resume','check')),
    session_id TEXT REFERENCES sessions(id),
    role_generation_id TEXT REFERENCES role_generations(id),
    resume_invocation_id TEXT REFERENCES resume_invocations(id),
    transcript_epoch TEXT,
    check_run_id TEXT REFERENCES check_runs(id),
    process_identity_json TEXT CHECK(process_identity_json IS NULL OR
        (json_valid(process_identity_json) AND json_type(process_identity_json)='object')),
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK(status IN ('pending','stop_requested','quiescent','recovery_required')),
    created_at TEXT NOT NULL,
    observed_at TEXT NOT NULL,
    restore_invalidated_at TEXT,
    CHECK((target_kind='session' AND session_id IS NOT NULL AND role_generation_id IS NOT NULL
         AND transcript_epoch IS NOT NULL AND resume_invocation_id IS NULL AND check_run_id IS NULL)
        OR (target_kind='resume' AND session_id IS NOT NULL AND role_generation_id IS NOT NULL
         AND transcript_epoch IS NOT NULL AND resume_invocation_id IS NOT NULL AND check_run_id IS NULL)
        OR (target_kind='check' AND check_run_id IS NOT NULL AND session_id IS NULL
         AND role_generation_id IS NULL AND transcript_epoch IS NULL AND resume_invocation_id IS NULL)),
    CHECK(transcript_epoch IS NULL OR length(trim(transcript_epoch))>0)
);
CREATE UNIQUE INDEX recipe_schedule_stop_targets_session ON recipe_schedule_stop_targets(occurrence_id,session_id,transcript_epoch)
    WHERE target_kind='session';
CREATE UNIQUE INDEX recipe_schedule_stop_targets_resume ON recipe_schedule_stop_targets(occurrence_id,resume_invocation_id)
    WHERE target_kind='resume';
CREATE UNIQUE INDEX recipe_schedule_stop_targets_check ON recipe_schedule_stop_targets(occurrence_id,check_run_id)
    WHERE target_kind='check';

-- Project knowledge, memory and ledger

CREATE TABLE knowledge_entries (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    version INTEGER NOT NULL CHECK(version >= 1),
    latest_draft_id TEXT,
    approved_revision_id TEXT,
    archived_at TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(project_id,id),
    FOREIGN KEY(id,latest_draft_id) REFERENCES knowledge_revisions(entry_id,id),
    FOREIGN KEY(id,approved_revision_id) REFERENCES knowledge_revisions(entry_id,id)
);
CREATE INDEX knowledge_entries_project ON knowledge_entries(project_id,id);

CREATE TABLE knowledge_revisions (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES knowledge_entries(id),
    parent_revision_id TEXT REFERENCES knowledge_revisions(id),
    body_json TEXT NOT NULL CHECK(json_valid(body_json)),
    content_hash TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(entry_id,id),
    FOREIGN KEY(entry_id,parent_revision_id) REFERENCES knowledge_revisions(entry_id,id)
);

CREATE TABLE knowledge_events (
    id TEXT PRIMARY KEY,
    entry_id TEXT NOT NULL REFERENCES knowledge_entries(id),
    revision_id TEXT,
    replaced_revision_id TEXT,
    kind TEXT NOT NULL CHECK(kind IN ('draft','approved','archived')),
    actor TEXT NOT NULL,
    entry_version INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY(entry_id,revision_id) REFERENCES knowledge_revisions(entry_id,id),
    FOREIGN KEY(entry_id,replaced_revision_id) REFERENCES knowledge_revisions(entry_id,id),
    UNIQUE(entry_id,entry_version)
);

CREATE TABLE knowledge_observations (
    id TEXT PRIMARY KEY,
    revision_id TEXT NOT NULL REFERENCES knowledge_revisions(id),
    observation_json TEXT NOT NULL CHECK(json_valid(observation_json)),
    fingerprint TEXT NOT NULL,
    checked_at TEXT NOT NULL
);
CREATE INDEX knowledge_observations_revision ON knowledge_observations(revision_id,checked_at);

CREATE TABLE knowledge_operation_receipts (
    operation_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    request_hash TEXT NOT NULL,
    result_json TEXT NOT NULL CHECK(json_valid(result_json)),
    created_at TEXT NOT NULL
);

CREATE TABLE knowledge_manifests (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),
    manifest_json TEXT NOT NULL CHECK(json_valid(manifest_json)),
    manifest_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE knowledge_manifest_items (
    manifest_id TEXT NOT NULL REFERENCES knowledge_manifests(id),
    position INTEGER NOT NULL CHECK(position >= 0 AND position < 16),
    entry_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    PRIMARY KEY(manifest_id,position),
    FOREIGN KEY(entry_id,revision_id) REFERENCES knowledge_revisions(entry_id,id)
);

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

CREATE TABLE lesson_suppressions (
    project_id TEXT NOT NULL,
    content_key TEXT NOT NULL,
    correction_id TEXT NOT NULL,
    PRIMARY KEY(project_id,content_key),
    FOREIGN KEY(project_id,correction_id) REFERENCES project_ledger(project_id,id)
);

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

CREATE TABLE lesson_selections (
    attempt_id TEXT PRIMARY KEY NOT NULL REFERENCES attempts(id),
    project_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    memory_revision TEXT NOT NULL,
    references_json TEXT NOT NULL CHECK(json_valid(references_json) AND json_type(references_json)='array'
        AND json_array_length(references_json)<=3),
    generation INTEGER NOT NULL DEFAULT 0
);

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
    served_at TEXT,
    reasons_json TEXT CHECK(reasons_json IS NULL OR
        (json_valid(reasons_json) AND json_array_length(reasons_json)=json_array_length(references_json)))
);
CREATE INDEX lesson_by_task ON lesson_receipts(project_id,task_id,reserved_at DESC,id DESC);

CREATE TABLE project_memory (
    project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0
);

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

-- Service state, recovery and history

CREATE TABLE instance_settings (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    version INTEGER NOT NULL,
    auto_resume_eligible INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE state_revision (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    revision INTEGER NOT NULL CHECK(typeof(revision) = 'integer' AND revision >= 0)
);

CREATE TABLE controls (
    id TEXT PRIMARY KEY,
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    role_generation_id TEXT REFERENCES role_generations(id),
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    expected_version INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    requested_operation_id TEXT
);

CREATE TABLE recovery_records (
    id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES sessions(id),
    attempt_id TEXT REFERENCES attempts(id),
    state TEXT NOT NULL,
    process_identity_json TEXT,
    detail_json TEXT NOT NULL,
    resolved_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX recovery_records_state ON recovery_records(state, created_at);

CREATE TABLE restart_candidates (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id),
    attempt_id TEXT NOT NULL REFERENCES attempts(id),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    source TEXT NOT NULL,
    state TEXT NOT NULL,
    reason TEXT NOT NULL,
    requested_by TEXT,
    result_json TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX restart_candidates_state ON restart_candidates(state,updated_at);

CREATE TABLE audit_events (
    id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    actor_id TEXT,
    event_code TEXT NOT NULL,
    entity_kind TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    old_version INTEGER,
    new_version INTEGER,
    detail_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX audit_events_operation ON audit_events(operation_id);
CREATE INDEX audit_events_entity ON audit_events(entity_kind, entity_id, created_at);

CREATE TABLE operation_receipts (
    operation_id TEXT NOT NULL,
    actor_key TEXT NOT NULL,
    operation_kind TEXT NOT NULL,
    request_hash TEXT NOT NULL,
    result_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(operation_id, actor_key, operation_kind)
);
CREATE UNIQUE INDEX one_pending_checkout_delivery ON operation_receipts(actor_key)
WHERE operation_kind='taskdeck_delivery_pending';

CREATE VIEW pending_publications AS
SELECT actor_key AS task_id, json_extract(result_json,'$.target.project_id') AS project_id,
       json_extract(result_json,'$.repository_identity') AS repository_identity
FROM operation_receipts r
WHERE operation_kind='pull_request_v5'
  AND json_extract(result_json,'$.state') IN ('pushing','updating','creating','interrupted','merging','queued')
  AND NOT EXISTS(SELECT 1 FROM operation_receipts newer
    WHERE newer.operation_kind='pull_request_v5' AND newer.actor_key=r.actor_key
      AND json_extract(newer.result_json,'$.sequence')>json_extract(r.result_json,'$.sequence'));

CREATE VIEW delivery_holds AS
SELECT coalesce(h.repository_identity,p.repository_identity) AS repository_identity,h.project_id,h.task_id
FROM pending_publications h LEFT JOIN projects p ON p.id=h.project_id
UNION ALL
SELECT actor_key,json_extract(result_json,'$.target.project_id'),NULL
FROM operation_receipts WHERE operation_kind='taskdeck_delivery_pending';

CREATE VIEW delivery_blocked_attempts AS
SELECT a.id AS attempt_id FROM attempts a JOIN tasks t ON t.id=a.task_id
JOIN projects p ON p.id=t.project_id JOIN delivery_holds h
 ON h.repository_identity=p.repository_identity OR h.task_id=t.id OR h.repository_identity IS NULL;

CREATE VIEW checkout_mutations AS
SELECT attempt_id FROM freeze_intents WHERE kind='candidate' AND state IN ('reserved','capturing','recovery_required')
UNION ALL SELECT parent_attempt_id FROM rework_intents WHERE state IN ('materializing','recovery_required')
UNION ALL SELECT new_attempt_id FROM rework_intents WHERE state IN ('materializing','recovery_required')
UNION ALL SELECT w.attempt_id FROM workspace_setup_runs s JOIN workspaces w ON w.id=s.workspace_id
 WHERE s.state='preparing'
UNION ALL SELECT a.id FROM workspace_cleanup c JOIN attempts a ON a.task_id=c.task_id WHERE c.intent IS NOT NULL;

CREATE VIEW blocked_checkout_actors AS
SELECT attempt_id FROM delivery_blocked_attempts UNION ALL SELECT attempt_id FROM checkout_mutations;

CREATE TRIGGER pending_publication_end BEFORE INSERT ON task_ends
WHEN EXISTS(SELECT 1 FROM pending_publications WHERE task_id=NEW.task_id)
BEGIN SELECT RAISE(ABORT,'Refresh the pending publication before ending this task.'); END;

CREATE TRIGGER pending_publication_destination BEFORE UPDATE ON delivery_repositories
WHEN EXISTS(SELECT 1 FROM pending_publications WHERE project_id=OLD.project_id)
BEGIN SELECT RAISE(ABORT,'Refresh the pending publication before changing its destination.'); END;

CREATE TABLE attention_observations (
    id TEXT PRIMARY KEY,
    entity_kind TEXT NOT NULL CHECK(entity_kind IN (
        'session','attempt','guidance_message','permission_request','resume_rejection','role_lane')),
    entity_key TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN (
        'process_without_accepted_turn','quiet_turn','attempt_without_live_session',
        'guidance_unaccepted','permission_on_exited_session','resume_failure_after_acceptance',
        'busy_after_exit','recurring_block')),
    task_id TEXT,
    attempt_id TEXT,
    role TEXT,
    lane_id TEXT,
    role_generation_id TEXT,
    session_id TEXT,
    transcript_epoch TEXT,
    source_id TEXT,
    state TEXT NOT NULL CHECK(state IN ('candidate','open','resolved')),
    evidence_fingerprint TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    uncertain INTEGER NOT NULL DEFAULT 0 CHECK(uncertain IN (0,1)),
    first_seen_at TEXT NOT NULL,
    last_seen_at TEXT NOT NULL,
    observed_since TEXT NOT NULL,
    last_eligible_at TEXT,
    confirmations INTEGER NOT NULL DEFAULT 0 CHECK(confirmations BETWEEN 0 AND 2),
    recurrence_count INTEGER NOT NULL DEFAULT 0 CHECK(recurrence_count BETWEEN 0 AND 2),
    last_counted_result_id TEXT,
    last_counted_result_rowid INTEGER,
    reset_watermark_rowid INTEGER,
    reset_evidence_json TEXT,
    opened_at TEXT,
    resolved_at TEXT,
    resolution_reason TEXT,
    UNIQUE(entity_kind, entity_key, kind),
    CHECK(state!='open' OR opened_at IS NOT NULL),
    CHECK((state='resolved') = (resolved_at IS NOT NULL)),
    CHECK((resolved_at IS NULL) = (resolution_reason IS NULL))
);
CREATE INDEX attention_observations_state ON attention_observations(state, kind);
CREATE INDEX attention_observations_attempt ON attention_observations(attempt_id, state);
CREATE INDEX attention_observations_session ON attention_observations(session_id, state);

CREATE TABLE history_pane_views (
    id TEXT PRIMARY KEY,
    operation_id TEXT NOT NULL UNIQUE,
    request_hash TEXT NOT NULL,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role_generation_id TEXT REFERENCES role_generations(id),
    transcript_epoch TEXT NOT NULL,
    high_water_sequence INTEGER NOT NULL CHECK(high_water_sequence >= 0),
    export_hash TEXT,
    service_boot_id TEXT NOT NULL,
    workspace_id TEXT,
    surface_id TEXT,
    state TEXT NOT NULL CHECK(state IN ('reserved','opened','unknown','failed','closed')),
    failure_reason TEXT,
    retry_allowed INTEGER NOT NULL DEFAULT 0 CHECK(retry_allowed IN (0,1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(retry_allowed = 0 OR state = 'failed')
);
CREATE INDEX history_pane_views_session ON history_pane_views(session_id, transcript_epoch, created_at);

CREATE VIEW withdrawn_lessons AS
SELECT p.project_id,p.entry_id FROM lesson_proposals p
WHERE EXISTS(SELECT 1 FROM lesson_withdrawals w WHERE w.project_id=p.project_id AND w.content_key=p.content_key)
   OR EXISTS(SELECT 1 FROM lesson_suppressions s WHERE s.project_id=p.project_id AND s.content_key=p.content_key);

-- Seed the singleton rows before installing change tracking.

INSERT INTO instance_settings(singleton, version, auto_resume_eligible, updated_at)
VALUES (1, 1, 0, strftime('%Y-%m-%dT%H:%M:%fZ','now'));

INSERT INTO state_revision(singleton, revision) VALUES (1, 0);

CREATE TABLE chat_settings (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version INTEGER NOT NULL,
    open_limit INTEGER NOT NULL CHECK(open_limit BETWEEN 1 AND 8),
    per_chat_bytes INTEGER NOT NULL CHECK(per_chat_bytes BETWEEN 1048576 AND 1073741824),
    total_bytes INTEGER NOT NULL CHECK(total_bytes BETWEEN per_chat_bytes AND 8589934592)
);
INSERT INTO chat_settings VALUES(1,1,3,67108864,536870912);

CREATE TABLE chats (
    id TEXT PRIMARY KEY NOT NULL,
    epoch TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    project_id TEXT REFERENCES projects(id),
    folder TEXT NOT NULL,
    folder_key TEXT NOT NULL,
    repository_identity TEXT,
    boot TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('opening','open','closing','held','closed')),
    reason TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1,
    paused INTEGER NOT NULL DEFAULT 0,
    used_bytes INTEGER NOT NULL DEFAULT 0,
    frame_count INTEGER NOT NULL DEFAULT 0 CHECK(frame_count>=0),
    dropped_bytes INTEGER NOT NULL DEFAULT 0,
    gaps INTEGER NOT NULL DEFAULT 0,
    recording_revision INTEGER NOT NULL DEFAULT 0,
    keyboard_requested INTEGER NOT NULL DEFAULT 0 CHECK(keyboard_requested IN (0,1)),
    attachment_revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE chat_members (
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    pid INTEGER NOT NULL,
    marker TEXT NOT NULL,
    pgid INTEGER NOT NULL,
    leader INTEGER NOT NULL,
    PRIMARY KEY(chat_id,pid,marker)
);
CREATE TABLE chat_output (
    chat_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    offset INTEGER NOT NULL,
    bytes BLOB NOT NULL CHECK(length(bytes) BETWEEN 1 AND 65536),
    PRIMARY KEY(chat_id,offset)
);
-- Only retained bytes and offsets advance the recording cursor. Omitted suffixes do not.
CREATE TRIGGER chat_output_insert AFTER INSERT ON chat_output
BEGIN UPDATE chats SET recording_revision=recording_revision+1 WHERE id=NEW.chat_id; END;
CREATE TRIGGER chat_output_update AFTER UPDATE ON chat_output
WHEN NEW.bytes IS NOT OLD.bytes OR NEW.offset IS NOT OLD.offset OR NEW.chat_id IS NOT OLD.chat_id
BEGIN UPDATE chats SET recording_revision=recording_revision+1 WHERE id IN (OLD.chat_id,NEW.chat_id); END;
CREATE TRIGGER chat_output_delete AFTER DELETE ON chat_output
BEGIN UPDATE chats SET recording_revision=recording_revision+1 WHERE id=OLD.chat_id; END;
CREATE TRIGGER state_revision_chats_insert AFTER INSERT ON chats
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_chats_delete AFTER DELETE ON chats
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_chats_update AFTER UPDATE ON chats
WHEN OLD.id IS NOT NEW.id OR OLD.epoch IS NOT NEW.epoch OR OLD.title IS NOT NEW.title
  OR OLD.project_id IS NOT NEW.project_id OR OLD.folder IS NOT NEW.folder OR OLD.folder_key IS NOT NEW.folder_key
  OR OLD.repository_identity IS NOT NEW.repository_identity OR OLD.boot IS NOT NEW.boot
  OR OLD.state IS NOT NEW.state OR OLD.reason IS NOT NEW.reason OR OLD.version IS NOT NEW.version
  OR OLD.paused IS NOT NEW.paused OR OLD.keyboard_requested IS NOT NEW.keyboard_requested
  OR OLD.attachment_revision IS NOT NEW.attachment_revision
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_chat_settings_insert AFTER INSERT ON chat_settings
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_chat_settings_delete AFTER DELETE ON chat_settings
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_chat_settings_update AFTER UPDATE ON chat_settings
WHEN OLD.singleton IS NOT NEW.singleton OR OLD.version IS NOT NEW.version OR OLD.open_limit IS NOT NEW.open_limit
  OR OLD.per_chat_bytes IS NOT NEW.per_chat_bytes OR OLD.total_bytes IS NOT NEW.total_bytes
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Both directions of the lease use the same canonical project and Git identities.
CREATE VIEW chat_project_leases AS
SELECT p.id AS project_id,p.repository_identity,c.id AS chat_id FROM projects p JOIN chats c
 ON c.state!='closed' AND (c.repository_identity=p.repository_identity
   OR instr(c.folder||'/',p.repository_path||'/')=1 OR instr(p.repository_path||'/',c.folder||'/')=1);
CREATE TRIGGER chat_delivery BEFORE INSERT ON operation_receipts
WHEN NEW.operation_kind='taskdeck_delivery_pending'
 AND EXISTS(SELECT 1 FROM chat_project_leases WHERE repository_identity=NEW.actor_key
    OR project_id=json_extract(NEW.result_json,'$.target.project_id'))
BEGIN SELECT RAISE(ABORT,'Close the chat in this folder before publication or merge.'); END;
CREATE TRIGGER chat_delivery_update BEFORE UPDATE OF actor_key,operation_kind,result_json ON operation_receipts
WHEN NEW.operation_kind='taskdeck_delivery_pending'
 AND EXISTS(SELECT 1 FROM chat_project_leases WHERE repository_identity=NEW.actor_key
    OR project_id=json_extract(NEW.result_json,'$.target.project_id'))
BEGIN SELECT RAISE(ABORT,'Close the chat in this folder before publication or merge.'); END;
CREATE TRIGGER chat_project_insert BEFORE INSERT ON projects
WHEN EXISTS(SELECT 1 FROM chats c WHERE c.state!='closed' AND
 (c.repository_identity=NEW.repository_identity OR instr(c.folder||'/',NEW.repository_path||'/')=1
  OR instr(NEW.repository_path||'/',c.folder||'/')=1))
BEGIN SELECT RAISE(ABORT,'Close the chat in this folder before adding the project.'); END;
CREATE TRIGGER chat_project_relink BEFORE UPDATE OF repository_identity,repository_path ON projects
WHEN (OLD.repository_identity!=NEW.repository_identity OR OLD.repository_path!=NEW.repository_path)
 AND (EXISTS(SELECT 1 FROM chat_project_leases WHERE project_id=OLD.id)
 OR EXISTS(SELECT 1 FROM chats c WHERE c.state!='closed' AND
 (c.repository_identity=NEW.repository_identity OR instr(c.folder||'/',NEW.repository_path||'/')=1
  OR instr(NEW.repository_path||'/',c.folder||'/')=1)))
BEGIN SELECT RAISE(ABORT,'Close the chat before relinking this folder.'); END;
CREATE TRIGGER chat_workspace_insert BEFORE INSERT ON workspaces
WHEN EXISTS(SELECT 1 FROM chats c WHERE c.state!='closed' AND
 (instr(c.folder||'/',NEW.path||'/')=1 OR instr(NEW.path||'/',c.folder||'/')=1))
BEGIN SELECT RAISE(ABORT,'Close the chat in this workspace first.'); END;
CREATE TRIGGER chat_workspace_move BEFORE UPDATE OF path ON workspaces
WHEN OLD.path!=NEW.path AND EXISTS(SELECT 1 FROM chats c WHERE c.state!='closed' AND
 (instr(c.folder||'/',NEW.path||'/')=1 OR instr(NEW.path||'/',c.folder||'/')=1))
BEGIN SELECT RAISE(ABORT,'Close the chat in this workspace first.'); END;
CREATE VIEW chat_blocked_attempts AS
SELECT a.id AS attempt_id,l.chat_id FROM attempts a JOIN tasks t ON t.id=a.task_id
 JOIN chat_project_leases l ON l.project_id=t.project_id
 JOIN projects p ON p.id=t.project_id
 LEFT JOIN workspaces w ON w.attempt_id=a.id
 WHERE w.id IS NULL OR w.path=p.repository_path OR CASE WHEN json_valid(w.policy_json)
    THEN coalesce(json_extract(w.policy_json,'$.workspace_mode'),'')!='isolated_worktree' ELSE 1 END;
CREATE TRIGGER chat_claim BEFORE INSERT ON claims
WHEN NEW.state IN ('reserved','launching','running','stopping','unknown')
 AND EXISTS(SELECT 1 FROM chat_blocked_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before starting work in the Original folder.'); END;
CREATE TRIGGER chat_readmit BEFORE UPDATE OF state,attempt_id ON claims
WHEN NEW.state IN ('reserved','launching','running','stopping') AND (OLD.state!=NEW.state OR OLD.attempt_id!=NEW.attempt_id)
 AND EXISTS(SELECT 1 FROM chat_blocked_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before continuing work in the Original folder.'); END;
CREATE TRIGGER chat_launch BEFORE INSERT ON launch_permits
WHEN EXISTS(SELECT 1 FROM chat_blocked_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before launching in the Original folder.'); END;
CREATE TRIGGER chat_session BEFORE INSERT ON sessions
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN chat_blocked_attempts b ON b.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before launching in the Original folder.'); END;
CREATE TRIGGER chat_resume BEFORE INSERT ON resume_invocations
WHEN EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            JOIN chat_blocked_attempts b ON b.attempt_id=g.attempt_id WHERE s.id=NEW.session_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before resuming in the Original folder.'); END;
CREATE TRIGGER delivery_surface BEFORE INSERT ON cmux_task_workspaces
WHEN NEW.state IN ('opening','open') AND EXISTS(SELECT 1 FROM tasks t JOIN projects p ON p.id=t.project_id
 JOIN delivery_holds h ON h.repository_identity=p.repository_identity OR h.repository_identity IS NULL WHERE t.id=NEW.task_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge before opening a terminal.'); END;
CREATE TRIGGER delivery_launch BEFORE INSERT ON launch_permits
WHEN NEW.state='issued' AND EXISTS(SELECT 1 FROM blocked_checkout_actors WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before launching.'); END;
CREATE TRIGGER delivery_session BEFORE INSERT ON sessions
WHEN NEW.status NOT IN ('exited','launch_failed')
 AND EXISTS(SELECT 1 FROM role_generations g JOIN blocked_checkout_actors b ON b.attempt_id=g.attempt_id
 WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before launching.'); END;
CREATE TRIGGER delivery_restart BEFORE UPDATE OF status,desired_running,transcript_epoch ON sessions
WHEN ((NEW.status IN ('launch_reserved','running') AND NEW.status!=OLD.status)
 OR NEW.desired_running>OLD.desired_running OR NEW.transcript_epoch IS NOT OLD.transcript_epoch)
 AND EXISTS(SELECT 1 FROM role_generations g JOIN blocked_checkout_actors b ON b.attempt_id=g.attempt_id
 WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before restarting.'); END;
CREATE TRIGGER delivery_resume BEFORE INSERT ON resume_invocations
WHEN EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
 JOIN blocked_checkout_actors b ON b.attempt_id=g.attempt_id WHERE s.id=NEW.session_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before resuming.'); END;
CREATE TRIGGER delivery_check BEFORE INSERT ON check_runs
WHEN NEW.status IN ('launch_reserved','running')
 AND EXISTS(SELECT 1 FROM blocked_checkout_actors WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before checking.'); END;
CREATE TRIGGER delivery_check_restart BEFORE UPDATE OF status ON check_runs
WHEN NEW.status IN ('launch_reserved','running') AND OLD.status!=NEW.status
 AND EXISTS(SELECT 1 FROM blocked_checkout_actors WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or workspace operation before checking.'); END;
CREATE TRIGGER delivery_rework BEFORE INSERT ON rework_intents
WHEN EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=NEW.parent_attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge before requesting changes.'); END;
CREATE TRIGGER delivery_materialize BEFORE UPDATE OF state ON rework_intents
WHEN NEW.state='materializing' AND OLD.state!=NEW.state
 AND EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=NEW.parent_attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge before preparing changes.'); END;
CREATE TRIGGER delivery_setup BEFORE INSERT ON workspace_setup_runs
WHEN EXISTS(SELECT 1 FROM workspaces w JOIN delivery_blocked_attempts b ON b.attempt_id=w.attempt_id
 WHERE w.id=NEW.workspace_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge before setup.'); END;
CREATE TRIGGER delivery_freeze BEFORE INSERT ON freeze_intents
WHEN EXISTS(SELECT 1 FROM delivery_blocked_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge before review.'); END;

CREATE TRIGGER chat_check BEFORE INSERT ON check_runs
WHEN EXISTS(SELECT 1 FROM chat_blocked_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'Close the chat before checking the Original folder.'); END;


-- Each visible row change advances the service revision inside the same transaction.
-- Update predicates omit liveness fields to avoid refreshing the UI on every heartbeat.
-- Business rules and revision triggers are grouped by the table they observe.

CREATE TRIGGER state_revision_projects_insert AFTER INSERT ON projects
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_projects_update AFTER UPDATE ON projects
WHEN OLD.id IS NOT NEW.id OR OLD.display_name IS NOT NEW.display_name
  OR OLD.repository_path IS NOT NEW.repository_path
  OR OLD.repository_identity IS NOT NEW.repository_identity
  OR OLD.base_revision IS NOT NEW.base_revision OR OLD.queue_paused IS NOT NEW.queue_paused
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.version IS NOT NEW.version OR OLD.settings_json IS NOT NEW.settings_json
  OR OLD.internal_purpose IS NOT NEW.internal_purpose
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_projects_delete AFTER DELETE ON projects
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER delivery_project_relink BEFORE UPDATE OF repository_path,repository_identity ON projects
WHEN (NEW.repository_path IS NOT OLD.repository_path OR NEW.repository_identity IS NOT OLD.repository_identity)
 AND (EXISTS (SELECT 1 FROM operation_receipts WHERE operation_kind='taskdeck_delivery_pending'
    AND json_extract(result_json,'$.target.project_id')=OLD.id)
    OR EXISTS(SELECT 1 FROM pending_publications WHERE project_id=OLD.id))
BEGIN SELECT RAISE(ABORT,'Resolve pending publication before relinking.'); END;

CREATE TRIGGER state_revision_tasks_insert AFTER INSERT ON tasks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_tasks_delete AFTER DELETE ON tasks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_tasks_update AFTER UPDATE ON tasks
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id OR OLD.title IS NOT NEW.title
  OR OLD.description IS NOT NEW.description
  OR OLD.acceptance_criteria_json IS NOT NEW.acceptance_criteria_json
  OR OLD.priority IS NOT NEW.priority OR OLD.manual_order IS NOT NEW.manual_order
  OR OLD.lifecycle IS NOT NEW.lifecycle OR OLD.attention IS NOT NEW.attention
  OR OLD.version IS NOT NEW.version OR OLD.archived_at IS NOT NEW.archived_at
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.role_overrides_json IS NOT NEW.role_overrides_json OR OLD.ready_at IS NOT NEW.ready_at
  OR OLD.legacy_json IS NOT NEW.legacy_json
  OR OLD.knowledge_selection_json IS NOT NEW.knowledge_selection_json
  OR OLD.knowledge_preparation_json IS NOT NEW.knowledge_preparation_json
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER delivery_task_archive BEFORE UPDATE OF archived_at ON tasks
WHEN NEW.archived_at IS NOT NULL AND (EXISTS (
    SELECT 1 FROM operation_receipts WHERE operation_kind='taskdeck_delivery_pending'
    AND json_extract(result_json,'$.target.task_id')=OLD.id)
    OR EXISTS(SELECT 1 FROM pending_publications WHERE task_id=OLD.id))
BEGIN SELECT RAISE(ABORT,'Resolve pending publication before archiving.'); END;

CREATE TRIGGER state_revision_ideas_insert AFTER INSERT ON ideas
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_ideas_update AFTER UPDATE ON ideas
WHEN OLD.id IS NOT NEW.id OR OLD.version IS NOT NEW.version
  OR OLD.snapshot_json IS NOT NEW.snapshot_json OR OLD.converted_task_id IS NOT NEW.converted_task_id
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_ideas_delete AFTER DELETE ON ideas
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_ends_insert AFTER INSERT ON task_ends
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER state_revision_task_ends_update AFTER UPDATE ON task_ends
WHEN OLD.task_id IS NOT NEW.task_id OR OLD.end_id IS NOT NEW.end_id OR OLD.version IS NOT NEW.version
  OR OLD.choice IS NOT NEW.choice OR OLD.phase IS NOT NEW.phase OR OLD.reason IS NOT NEW.reason
  OR OLD.scope_hash IS NOT NEW.scope_hash OR OLD.review_key IS NOT NEW.review_key
  OR OLD.draft_id IS NOT NEW.draft_id OR OLD.stop_started_at IS NOT NEW.stop_started_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;
CREATE TRIGGER state_revision_task_ends_delete AFTER DELETE ON task_ends
BEGIN UPDATE state_revision SET revision = revision + 1; END;

-- These fences also cover stale commands admitted before End acquired the writer.
CREATE TRIGGER end_task_transition BEFORE UPDATE OF lifecycle,version,archived_at ON tasks
WHEN EXISTS(SELECT 1 FROM task_ends e WHERE e.task_id=OLD.id AND
    (NEW.version!=e.version OR NEW.archived_at IS NOT OLD.archived_at
     OR NEW.lifecycle!=CASE WHEN e.phase='ended' THEN 'cancelled' ELSE 'ending' END))
BEGIN SELECT RAISE(ABORT,'End owns this task. Refresh the task.'); END;
CREATE TRIGGER end_new_attempt BEFORE INSERT ON attempts
WHEN EXISTS(SELECT 1 FROM task_ends WHERE task_id=NEW.task_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new attempt'); END;
CREATE TRIGGER end_resume_attempt BEFORE UPDATE OF status,phase,accepted_snapshot_id,human_acceptance_at ON attempts
WHEN EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=OLD.id AND
    (NEW.human_acceptance_at IS NOT OLD.human_acceptance_at OR NEW.accepted_snapshot_id IS NOT OLD.accepted_snapshot_id
     OR NEW.phase IS NOT OLD.phase OR (NEW.status!=OLD.status AND
        NOT (e.phase='ended' AND NEW.status='cancelled') AND NEW.status NOT IN ('needs_recovery','held','needs_input','restart_parked'))))
BEGIN SELECT RAISE(ABORT,'End prevents continuing or accepting this attempt'); END;
CREATE TRIGGER end_new_claim BEFORE INSERT ON claims
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new claim'); END;
CREATE TRIGGER end_claim_binding BEFORE UPDATE OF attempt_id,task_id,repository_identity,separate_workspace ON claims
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id IN (OLD.attempt_id,NEW.attempt_id))
 AND (NEW.attempt_id!=OLD.attempt_id OR NEW.task_id!=OLD.task_id OR NEW.repository_identity!=OLD.repository_identity
      OR NEW.separate_workspace IS NOT OLD.separate_workspace)
BEGIN SELECT RAISE(ABORT,'End owns this workspace claim'); END;
CREATE TRIGGER end_retain_claim BEFORE UPDATE OF state ON claims
WHEN NEW.state!=OLD.state AND EXISTS(SELECT 1 FROM task_end_attempts e WHERE e.attempt_id=OLD.attempt_id
    AND NOT (e.phase='ended' AND NEW.state='cancelled')
    AND NOT (e.phase!='ended' AND OLD.state='reserved' AND NEW.state='running'
        AND EXISTS(SELECT 1 FROM workspaces WHERE attempt_id=OLD.attempt_id AND state='ready'))
    AND (e.phase='ended' OR NEW.state NOT IN ('unknown','stopping')))
BEGIN SELECT RAISE(ABORT,'End requires verified ownership before releasing a claim'); END;
CREATE TRIGGER end_new_permit BEFORE INSERT ON launch_permits
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents dispatch'); END;
CREATE TRIGGER end_new_generation BEFORE INSERT ON role_generations
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new role generation'); END;
CREATE TRIGGER end_new_session BEFORE INSERT ON sessions
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new session'); END;
CREATE TRIGGER end_resume_session BEFORE UPDATE OF transcript_epoch,launch_state,desired_running ON sessions
WHEN (NEW.desired_running>OLD.desired_running
    OR (NEW.launch_state IN ('reserved','spawning') AND OLD.launch_state!=NEW.launch_state))
 AND EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents resuming this session'); END;
CREATE TRIGGER end_new_resume BEFORE INSERT ON resume_invocations
WHEN EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
            JOIN task_end_attempts e ON e.attempt_id=g.attempt_id WHERE s.id=NEW.session_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new invocation'); END;
CREATE TRIGGER end_new_lease BEFORE INSERT ON input_leases
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents taking input control'); END;
CREATE TRIGGER end_new_attachment BEFORE INSERT ON cmux_task_workspaces
WHEN EXISTS(SELECT 1 FROM task_ends WHERE task_id=NEW.task_id)
BEGIN SELECT RAISE(ABORT,'End prevents opening another terminal'); END;
CREATE TRIGGER end_new_guidance BEFORE INSERT ON guidance_messages
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents sending guidance'); END;
CREATE TRIGGER end_new_permission BEFORE INSERT ON permission_requests
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents requesting access'); END;
CREATE TRIGGER end_new_check BEFORE INSERT ON check_runs
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new check'); END;
CREATE TRIGGER end_new_capture BEFORE INSERT ON freeze_intents
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new workspace capture'); END;
CREATE TRIGGER end_new_review BEFORE INSERT ON review_requests
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new review'); END;
CREATE TRIGGER local_review_required BEFORE INSERT ON review_requests
WHEN NEW.review_kind IN ('code','final') AND NEW.delivery_state IN ('reserved','launching')
 AND (EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=NEW.attempt_id)
   OR EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=NEW.attempt_id))
 AND NOT EXISTS(SELECT 1 FROM sealed_local_candidates s JOIN attempts a ON a.id=s.attempt_id
     WHERE s.attempt_id=NEW.attempt_id AND s.candidate_hash=NEW.candidate_hash AND a.candidate_hash=s.candidate_hash)
BEGIN SELECT RAISE(ABORT,'Finish the local commit before reserving a review'); END;
CREATE TRIGGER local_review_dispatch BEFORE UPDATE OF delivery_state ON review_requests
WHEN NEW.review_kind IN ('code','final') AND NEW.delivery_state IN ('reserved','launching','delivered')
 AND (EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=NEW.attempt_id)
   OR EXISTS(SELECT 1 FROM local_review_rounds WHERE attempt_id=NEW.attempt_id))
 AND NOT EXISTS(SELECT 1 FROM sealed_local_candidates s JOIN attempts a ON a.id=s.attempt_id
     WHERE s.attempt_id=NEW.attempt_id AND s.candidate_hash=NEW.candidate_hash AND a.candidate_hash=s.candidate_hash)
BEGIN SELECT RAISE(ABORT,'Finish the local commit before dispatching a review'); END;
CREATE TRIGGER end_review_dispatch BEFORE UPDATE OF delivery_state ON review_requests
WHEN NEW.delivery_state IN ('reserved','launching') AND NEW.delivery_state!=OLD.delivery_state
    AND EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents review dispatch'); END;
CREATE TRIGGER end_review_workspace BEFORE UPDATE OF state ON single_agent_review_deliveries
WHEN NEW.state IN ('materializing','launched') AND NEW.state!=OLD.state
    AND EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents review preparation'); END;
CREATE TRIGGER end_attach_surface BEFORE INSERT ON cmux_session_surfaces
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents opening a live terminal'); END;
CREATE TRIGGER end_attach_route BEFORE INSERT ON cmux_attachment_routes
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents live attachments'); END;
CREATE TRIGGER end_new_control BEFORE INSERT ON controls
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents another task control'); END;
CREATE TRIGGER end_new_switch BEFORE INSERT ON switch_intents
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents switching agents'); END;
CREATE TRIGGER end_new_probe BEFORE INSERT ON trip_runtime_admissions
WHEN EXISTS(SELECT 1 FROM task_ends WHERE task_id=NEW.task_id)
BEGIN SELECT RAISE(ABORT,'End prevents a new task preparation'); END;
CREATE TRIGGER end_authorize_probe BEFORE UPDATE OF attempt_id,state ON trip_runtime_probes
WHEN NEW.state IN ('authorized','running','awaiting_resume','evidence_recorded','published') AND EXISTS(
    SELECT 1 FROM trip_runtime_admissions r JOIN task_ends e ON e.task_id=r.task_id WHERE r.id=NEW.admission_id)
BEGIN SELECT RAISE(ABORT,'End prevents starting or publishing task preparation'); END;
CREATE TRIGGER end_new_result BEFORE INSERT ON role_results
WHEN EXISTS(SELECT 1 FROM role_generations g JOIN task_end_attempts e ON e.attempt_id=g.attempt_id
            WHERE g.id=NEW.role_generation_id)
BEGIN SELECT RAISE(ABORT,'End prevents submitting a result'); END;
CREATE TRIGGER end_writer_acceptance BEFORE UPDATE OF state ON workflow_result_bindings
WHEN NEW.state='accepted' AND OLD.state!='accepted'
    AND EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents acceptance'); END;
CREATE TRIGGER end_new_writer_result BEFORE INSERT ON workflow_result_bindings
WHEN EXISTS(SELECT 1 FROM task_end_attempts WHERE attempt_id=NEW.attempt_id)
BEGIN SELECT RAISE(ABORT,'End prevents submitting a writer result'); END;

CREATE TRIGGER state_revision_task_start_requests_insert AFTER INSERT ON task_start_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_start_requests_delete AFTER DELETE ON task_start_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_start_requests_update AFTER UPDATE ON task_start_requests
WHEN OLD.task_id IS NOT NEW.task_id OR OLD.start_id IS NOT NEW.start_id
  OR OLD.version IS NOT NEW.version OR OLD.branch IS NOT NEW.branch OR OLD.scope_hash IS NOT NEW.scope_hash
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workspace_setup_insert AFTER INSERT ON workspace_setup_runs
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_workspace_setup_update AFTER UPDATE ON workspace_setup_runs
WHEN (OLD.workspace_id,OLD.state,OLD.inventory_json)
  IS NOT (NEW.workspace_id,NEW.state,NEW.inventory_json)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_workspace_setup_delete AFTER DELETE ON workspace_setup_runs
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_starting_branches_insert AFTER INSERT ON project_starting_branches
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_project_starting_branches_update AFTER UPDATE ON project_starting_branches
WHEN (OLD.project_id,OLD.version,OLD.branch,OLD.checkout_json)
  IS NOT (NEW.project_id,NEW.version,NEW.branch,NEW.checkout_json)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_project_starting_branches_delete AFTER DELETE ON project_starting_branches
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_starting_branches_insert AFTER INSERT ON task_starting_branches
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_starting_branches_update AFTER UPDATE ON task_starting_branches
WHEN (OLD.task_id,OLD.branch,OLD.selected_tip) IS NOT (NEW.task_id,NEW.branch,NEW.selected_tip)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_starting_branches_delete AFTER DELETE ON task_starting_branches
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_workspace_plans_insert AFTER INSERT ON task_workspace_plans
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_workspace_plans_update AFTER UPDATE ON task_workspace_plans
WHEN (OLD.task_id,OLD.branch,OLD.reviewed_base,OLD.review_json,OLD.explicit_review,OLD.reserved_base)
  IS NOT (NEW.task_id,NEW.branch,NEW.reviewed_base,NEW.review_json,NEW.explicit_review,NEW.reserved_base)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_workspace_plans_delete AFTER DELETE ON task_workspace_plans
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_branch_owners_insert AFTER INSERT ON task_branch_owners
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_branch_owners_update AFTER UPDATE ON task_branch_owners
WHEN (OLD.attempt_id,OLD.task_id,OLD.workspace_id,OLD.parent,OLD.branch,OLD.head,OLD.generation,OLD.state)
  IS NOT (NEW.attempt_id,NEW.task_id,NEW.workspace_id,NEW.parent,NEW.branch,NEW.head,NEW.generation,NEW.state)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_task_branch_owners_delete AFTER DELETE ON task_branch_owners
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_local_review_rounds_insert AFTER INSERT ON local_review_rounds
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_local_review_rounds_update AFTER UPDATE ON local_review_rounds
WHEN (OLD.freeze_id,OLD.attempt_id,OLD.draft_id,OLD.draft_json,OLD.parent,OLD.proof,OLD.snapshot_id,
      OLD.candidate_hash,OLD.commit_oid,OLD.tree,OLD.subject,OLD.changed,OLD.resume_id,OLD.resume_version)
  IS NOT (NEW.freeze_id,NEW.attempt_id,NEW.draft_id,NEW.draft_json,NEW.parent,NEW.proof,NEW.snapshot_id,
          NEW.candidate_hash,NEW.commit_oid,NEW.tree,NEW.subject,NEW.changed,NEW.resume_id,NEW.resume_version)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_local_review_rounds_delete AFTER DELETE ON local_review_rounds
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Both generations and the baseline fingerprint contribute to parked claim proof.
CREATE TRIGGER state_revision_delivery_workspaces_insert AFTER INSERT ON delivery_workspaces
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_delivery_workspaces_update AFTER UPDATE ON delivery_workspaces
WHEN (OLD.workspace_id,OLD.generation) IS NOT (NEW.workspace_id,NEW.generation)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_delivery_workspaces_delete AFTER DELETE ON delivery_workspaces
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_cleanup_baselines_insert AFTER INSERT ON cleanup_baselines
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_cleanup_baselines_update AFTER UPDATE ON cleanup_baselines
WHEN (OLD.attempt_id,OLD.snapshot_id,OLD.fingerprint)
  IS NOT (NEW.attempt_id,NEW.snapshot_id,NEW.fingerprint)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_cleanup_baselines_delete AFTER DELETE ON cleanup_baselines
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- A task edit cannot turn an outstanding one-task Start into automatic queue authority.
CREATE TRIGGER task_start_invalidated AFTER UPDATE OF version, lifecycle, archived_at ON tasks
WHEN EXISTS (SELECT 1 FROM task_start_requests WHERE task_id=NEW.id
    AND (version<>NEW.version OR NEW.lifecycle<>'ready' OR NEW.archived_at IS NOT NULL))
BEGIN
    DELETE FROM task_start_requests WHERE task_id=NEW.id;
    UPDATE tasks SET lifecycle='backlog',ready_at=NULL,attention='needs_input'
    WHERE id=NEW.id AND lifecycle='ready';
END;

CREATE TRIGGER task_access_end AFTER UPDATE OF lifecycle, archived_at ON tasks
WHEN NEW.lifecycle IN ('backlog','cancelled','awaiting_review','done') OR NEW.archived_at IS NOT NULL
BEGIN
    UPDATE task_access_grants SET state='expired'
    WHERE task_id=NEW.id AND state IN ('queued','active');
END;

CREATE TRIGGER state_revision_task_dependencies_insert AFTER INSERT ON task_dependencies
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_dependencies_update AFTER UPDATE ON task_dependencies
WHEN OLD.task_id IS NOT NEW.task_id OR OLD.depends_on_task_id IS NOT NEW.depends_on_task_id
  OR OLD.integration_ref IS NOT NEW.integration_ref
  OR OLD.integration_commit IS NOT NEW.integration_commit
  OR OLD.verified_at IS NOT NEW.verified_at OR OLD.created_at IS NOT NEW.created_at
  OR OLD.integration_manifest_hash IS NOT NEW.integration_manifest_hash
  OR OLD.verification_json IS NOT NEW.verification_json
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_dependencies_delete AFTER DELETE ON task_dependencies
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_comments_insert AFTER INSERT ON task_comments BEGIN
    UPDATE state_revision SET revision=revision+1 WHERE singleton=1;
END;

CREATE TRIGGER state_revision_task_comments_update AFTER UPDATE ON task_comments
WHEN OLD.id IS NOT NEW.id OR OLD.task_id IS NOT NEW.task_id
  OR OLD.body IS NOT NEW.body OR OLD.actor_kind IS NOT NEW.actor_kind
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER state_revision_task_comments_delete AFTER DELETE ON task_comments BEGIN
    UPDATE state_revision SET revision=revision+1 WHERE singleton=1;
END;

CREATE TRIGGER state_revision_attempts_insert AFTER INSERT ON attempts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_attempts_update AFTER UPDATE ON attempts
WHEN OLD.id IS NOT NEW.id OR OLD.task_id IS NOT NEW.task_id
  OR OLD.context_id IS NOT NEW.context_id OR OLD.phase IS NOT NEW.phase
  OR OLD.base_revision IS NOT NEW.base_revision
  OR OLD.configuration_revision IS NOT NEW.configuration_revision
  OR OLD.status IS NOT NEW.status OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at OR OLD.parent_attempt_id IS NOT NEW.parent_attempt_id
  OR OLD.plan_hash IS NOT NEW.plan_hash OR OLD.plan_approved_at IS NOT NEW.plan_approved_at
  OR OLD.candidate_hash IS NOT NEW.candidate_hash
  OR OLD.accepted_snapshot_id IS NOT NEW.accepted_snapshot_id
  OR OLD.scope_hash IS NOT NEW.scope_hash
  OR OLD.configuration_hash IS NOT NEW.configuration_hash
  OR OLD.step_budget IS NOT NEW.step_budget
  OR OLD.last_coordinator_at IS NOT NEW.last_coordinator_at
  OR OLD.workflow_version IS NOT NEW.workflow_version
  OR OLD.workflow_hash IS NOT NEW.workflow_hash
  OR OLD.setup_operation_id IS NOT NEW.setup_operation_id
  OR OLD.upstream_source_hash IS NOT NEW.upstream_source_hash
  OR OLD.overlay_hash IS NOT NEW.overlay_hash
  OR OLD.structured_plan_id IS NOT NEW.structured_plan_id
  OR OLD.final_repair_round IS NOT NEW.final_repair_round
  OR OLD.legacy_migration_required IS NOT NEW.legacy_migration_required
  OR OLD.manager_conformance_revision IS NOT NEW.manager_conformance_revision
  OR OLD.selected_checks_revision IS NOT NEW.selected_checks_revision
  OR OLD.human_acceptance_at IS NOT NEW.human_acceptance_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_attempts_delete AFTER DELETE ON attempts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_claims_insert AFTER INSERT ON claims
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_claims_delete AFTER DELETE ON claims
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TABLE task_capacity (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version INTEGER NOT NULL,
    global_limit INTEGER NOT NULL CHECK(global_limit IN (1,2,3,4))
);
INSERT INTO task_capacity VALUES(1,1,2);
CREATE TABLE project_capacity (
    project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    task_limit INTEGER NOT NULL CHECK(task_limit IN (1,2,3,4))
);

CREATE TABLE provider_capacity (
    provider TEXT PRIMARY KEY NOT NULL CHECK(provider IN ('codex','claude','agy')),
    session_limit INTEGER NOT NULL CHECK(session_limit IN (1,2,3,4)),
    manager_limit INTEGER NOT NULL CHECK(manager_limit IN (0,1,2,3) AND manager_limit<session_limit)
);
INSERT INTO provider_capacity VALUES ('codex',2,1),('claude',2,1),('agy',2,1);

CREATE VIEW occupied_sessions AS
SELECT s.id AS session_id,NULL AS permit_id,s.provider,g.role,g.attempt_id
FROM sessions s LEFT JOIN role_generations g ON g.id=s.role_generation_id
WHERE s.status IN ('launch_reserved','running','interrupt_requested','recovery_required')
UNION ALL
SELECT NULL,l.id,json_extract(CASE WHEN l.switch_intent_id IS NULL THEN r.config_json
                                  ELSE i.config_json END,'$.provider'),l.role,l.attempt_id
FROM launch_permits l JOIN attempts a ON a.id=l.attempt_id
LEFT JOIN role_settings r ON r.task_id=a.task_id AND r.role=l.role AND r.revision=l.settings_revision
LEFT JOIN switch_intents i ON i.id=l.switch_intent_id
WHERE l.state='issued';

-- Only the host records a generation after verifying settled process evidence.
CREATE VIEW parkable_claims AS
SELECT c.id,c.task_id,c.attempt_id,o.generation,
       json_array(o.generation,d.generation,o.head,s.snapshot_id,s.candidate_hash) AS proof
FROM claims c
JOIN tasks t ON t.id=c.task_id JOIN projects p ON p.id=t.project_id
JOIN attempts a ON a.id=c.attempt_id AND a.task_id=t.id
JOIN task_branch_owners o ON o.attempt_id=a.id AND o.task_id=t.id AND o.state='owned'
JOIN workspaces w ON w.id=o.workspace_id AND w.attempt_id=a.id AND w.state='ready'
JOIN delivery_workspaces d ON d.workspace_id=w.id
JOIN sealed_local_candidates s ON s.attempt_id=a.id AND s.candidate_hash=a.candidate_hash
WHERE c.state='running' AND w.repository_identity=c.repository_identity AND p.repository_identity=w.repository_identity
 AND w.path!=p.repository_path AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_ownership')='owned_worktree'
 AND length(d.generation)=64 AND length(o.generation)>0 AND length(s.candidate_hash)=64
 AND json_extract(CASE WHEN json_valid(w.policy_json) THEN w.policy_json END,'$.workspace_mode')='isolated_worktree'
 AND EXISTS(SELECT 1 FROM role_generations g WHERE g.attempt_id=a.id)
 AND (c.separate_workspace IS NULL OR c.separate_workspace=w.id)
 AND ((t.lifecycle='awaiting_review' AND a.status='running' AND a.phase IN ('awaiting_human','awaiting_human_review')) OR
      (t.lifecycle='in_progress' AND a.status='rework_staging' AND c.parked_generation IS NOT NULL
       AND EXISTS(SELECT 1 FROM rework_intents i JOIN attempts child ON child.id=i.new_attempt_id
         WHERE i.parent_attempt_id=a.id AND i.state IN ('reserved','paused')
           AND child.task_id=t.id AND ((i.state='reserved' AND child.status='materialization_pending')
             OR (i.state='paused' AND child.status='held')))) OR
      (t.lifecycle='done' AND a.status='done' AND a.human_acceptance_at IS NOT NULL AND EXISTS(
        SELECT 1 FROM snapshots v WHERE v.id=a.accepted_snapshot_id AND v.complete=1 AND v.attempt_id=a.id
          AND v.workspace_id=w.id AND v.candidate_head=o.head AND v.manifest_hash=s.candidate_hash)))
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
      OR (x.status='exited' AND (x.capture_state!='complete' OR x.capture_error IS NOT NULL
        OR json_extract(CASE WHEN json_valid(x.exit_json) THEN x.exit_json END,'$.process_group_quiescent') IS NOT 1
        OR x.launch_state!='finished' OR x.recovery_anchor_json IS NULL OR x.process_identity_json IS NULL
        OR NOT EXISTS(SELECT 1 FROM session_processes sp WHERE sp.session_id=x.id)))
      OR EXISTS(SELECT 1 FROM resume_invocations i WHERE i.session_id=x.id AND i.state NOT IN ('exited','proven_nondelivery'))))
 AND NOT EXISTS(SELECT 1 FROM check_runs WHERE attempt_id=a.id AND
    (finished_at IS NULL OR status IN ('launch_reserved','running','launch_ambiguous','recovery_required')
     OR (launch_state!='proven_nondelivery' AND (launch_state!='finished' OR recovery_anchor_json IS NULL
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.capture_incomplete') IS NOT 0
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.descendants_remained_after_kill') IS NOT 0
       OR json_extract(CASE WHEN json_valid(evidence_json) THEN evidence_json END,'$.observed_stop.members_quiet') IS NOT 1
       OR NOT EXISTS(SELECT 1 FROM check_processes cp WHERE cp.check_id=check_runs.id)))));

CREATE VIEW parked_claims AS
SELECT p.* FROM parkable_claims p JOIN claims c ON c.id=p.id AND c.parked_generation=p.proof;
CREATE VIEW occupied_claims AS
SELECT c.* FROM claims c WHERE c.state IN ('reserved','launching','running','unknown','stopping')
 AND NOT EXISTS(SELECT 1 FROM parked_claims p WHERE p.id=c.id);

CREATE VIEW task_place_waits AS
SELECT t.id AS task_id,CASE
 WHEN (SELECT count(*) FROM occupied_claims)>=limits.global_limit THEN 'global active-work limit reached'
 WHEN (SELECT count(*) FROM occupied_claims c JOIN tasks other ON other.id=c.task_id
       WHERE other.project_id=t.project_id)>=coalesce(pc.task_limit,2) THEN 'project active-work limit reached'
 WHEN EXISTS(SELECT 1 FROM occupied_claims c LEFT JOIN workspaces w ON w.attempt_id=c.attempt_id
       WHERE c.repository_identity=p.repository_identity AND
        (coalesce(s.allow_parallel,0)=0 OR c.state!='running' OR w.state IS NOT 'ready'
         OR w.repository_identity IS NOT p.repository_identity
         OR (c.separate_workspace IS NULL AND w.path!=p.repository_path)))
      THEN 'Wait for Run alone or active repository work to finish.'
 WHEN s.workspace_mode='main_checkout' AND EXISTS(SELECT 1 FROM claims c
       WHERE c.repository_identity=p.repository_identity AND c.state='running')
      THEN 'A retained workspace still owns this repository.'
 END AS reason
FROM tasks t JOIN projects p ON p.id=t.project_id CROSS JOIN task_capacity limits
LEFT JOIN project_capacity pc ON pc.project_id=t.project_id
LEFT JOIN task_workflow_selections s ON s.task_id=t.id;

CREATE TRIGGER claims_task_admission BEFORE INSERT ON claims
BEGIN
 SELECT RAISE(ABORT,'new claims need admission') WHERE NEW.parked_generation IS NOT NULL;
 SELECT RAISE(ABORT,'global active-work limit reached') WHERE NEW.state IN ('reserved','launching','running','unknown','stopping')
 AND (SELECT count(*) FROM occupied_claims)>=(SELECT global_limit FROM task_capacity);
 SELECT RAISE(ABORT,'project capacity or Run alone conflict') WHERE NEW.state IN ('reserved','launching','running','unknown','stopping')
 AND EXISTS(SELECT 1 FROM task_place_waits WHERE task_id=NEW.task_id AND reason IS NOT NULL);
END;

CREATE TRIGGER claims_task_readmission BEFORE UPDATE OF state,parked_generation,attempt_id ON claims
WHEN NEW.state IN ('reserved','launching','running','stopping')
 AND (OLD.state NOT IN ('reserved','launching','running','unknown','stopping')
      OR (OLD.parked_generation IS NOT NULL AND (NEW.parked_generation IS NULL OR NEW.attempt_id!=OLD.attempt_id
          OR NEW.state!=OLD.state) AND EXISTS(SELECT 1 FROM parked_claims WHERE id=OLD.id)))
BEGIN
 SELECT RAISE(ABORT,'Resolve the pending publication or merge first.')
 WHERE NEW.state!='stopping' AND EXISTS(SELECT 1 FROM delivery_holds
   WHERE repository_identity=NEW.repository_identity OR repository_identity IS NULL);
 SELECT RAISE(ABORT,'global active-work limit reached')
 WHERE (SELECT count(*) FROM occupied_claims)>=(SELECT global_limit FROM task_capacity);
 SELECT RAISE(ABORT,'a separate workspace is still active')
 WHERE NEW.separate_workspace IS NULL AND EXISTS(
    SELECT 1 FROM occupied_claims WHERE repository_identity=NEW.repository_identity);
 SELECT RAISE(ABORT,'project capacity or Run alone conflict')
 WHERE EXISTS(SELECT 1 FROM task_place_waits WHERE task_id=NEW.task_id AND reason IS NOT NULL);
END;

CREATE TRIGGER park_verified_generation BEFORE UPDATE OF parked_generation ON claims
WHEN NEW.parked_generation IS NOT NULL AND NOT EXISTS(
 SELECT 1 FROM parkable_claims WHERE id=OLD.id AND proof=NEW.parked_generation)
BEGIN SELECT RAISE(ABORT,'workspace cannot park'); END;
CREATE TRIGGER clear_task_parking AFTER UPDATE OF state ON claims
WHEN NEW.state!='running' AND NEW.parked_generation IS NOT NULL
BEGIN UPDATE claims SET parked_generation=NULL WHERE id=NEW.id; END;
CREATE TRIGGER place_revision AFTER UPDATE OF parked_generation ON claims
WHEN OLD.parked_generation IS NOT NEW.parked_generation
BEGIN UPDATE state_revision SET revision=revision+1; END;

-- Reacquire in the same transaction, before a new actor can invalidate exit evidence.
CREATE TRIGGER place_launch BEFORE INSERT ON launch_permits WHEN NEW.state='issued'
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_review BEFORE INSERT ON review_requests WHEN NEW.delivery_state='reserved'
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_new_session BEFORE INSERT ON sessions WHEN NEW.status IN ('launch_reserved','running')
BEGIN
 UPDATE claims SET parked_generation=NULL WHERE parked_generation IS NOT NULL AND attempt_id IN
 (SELECT attempt_id FROM role_generations WHERE id=NEW.role_generation_id);
END;
CREATE TRIGGER place_role BEFORE INSERT ON role_generations
WHEN NEW.status IN ('launch_reserved','running')
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_replacement BEFORE UPDATE OF status ON role_generations
WHEN NEW.status IN ('launch_reserved','running') AND OLD.status!=NEW.status
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_resume BEFORE INSERT ON resume_invocations
BEGIN
 UPDATE claims SET parked_generation=NULL WHERE parked_generation IS NOT NULL AND attempt_id IN
 (SELECT g.attempt_id FROM role_generations g JOIN sessions s ON s.role_generation_id=g.id WHERE s.id=NEW.session_id);
END;
CREATE TRIGGER place_session BEFORE UPDATE OF status,desired_running,transcript_epoch ON sessions
WHEN (NEW.status IN ('launch_reserved','running') AND NEW.status!=OLD.status)
 OR NEW.desired_running>OLD.desired_running OR NEW.transcript_epoch IS NOT OLD.transcript_epoch
BEGIN
 UPDATE claims SET parked_generation=NULL WHERE parked_generation IS NOT NULL AND attempt_id IN
 (SELECT attempt_id FROM role_generations WHERE id=NEW.role_generation_id);
END;
CREATE TRIGGER place_check BEFORE INSERT ON check_runs WHEN NEW.status IN ('launch_reserved','running')
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_check_restart BEFORE UPDATE OF status ON check_runs
WHEN NEW.status IN ('launch_reserved','running') AND OLD.status!=NEW.status
BEGIN UPDATE claims SET parked_generation=NULL WHERE attempt_id=NEW.attempt_id AND parked_generation IS NOT NULL; END;
CREATE TRIGGER place_continue BEFORE UPDATE OF lifecycle ON tasks
WHEN OLD.lifecycle IN ('awaiting_review','done') AND NEW.lifecycle='in_progress'
 AND NOT EXISTS(SELECT 1 FROM attempts WHERE task_id=NEW.id AND status='materialization_pending')
BEGIN UPDATE claims SET parked_generation=NULL WHERE task_id=NEW.id AND parked_generation IS NOT NULL; END;

CREATE TRIGGER state_revision_claims_update AFTER UPDATE ON claims
WHEN (OLD.id,OLD.task_id,OLD.attempt_id,OLD.repository_identity,
       OLD.state,OLD.process_identity_json,OLD.created_at,OLD.updated_at,
       OLD.separate_workspace)
IS NOT (NEW.id,NEW.task_id,NEW.attempt_id,NEW.repository_identity,
       NEW.state,NEW.process_identity_json,NEW.created_at,NEW.updated_at,
       NEW.separate_workspace)
BEGIN UPDATE state_revision SET revision=revision+1; END;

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
AND (EXISTS (SELECT 1 FROM occupied_claims WHERE repository_identity=NEW.repository_identity)
 OR EXISTS(SELECT 1 FROM claims c JOIN parked_claims parked ON parked.id=c.id
   WHERE c.repository_identity=NEW.repository_identity AND (c.task_id=NEW.task_id OR NOT EXISTS(
     SELECT 1 FROM workspaces w JOIN task_branch_owners o ON o.workspace_id=w.id
     JOIN tasks t ON t.id=o.task_id JOIN projects p ON p.id=t.project_id
     WHERE w.attempt_id=NEW.attempt_id AND o.attempt_id=w.attempt_id AND t.id=NEW.task_id
       AND w.repository_identity=NEW.repository_identity AND w.state='reserved' AND o.state='reserved'
       AND w.path!=p.repository_path AND w.path!=(SELECT path FROM workspaces WHERE attempt_id=c.attempt_id)
       AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'))))
BEGIN SELECT RAISE(ABORT,'a separate workspace is still active'); END;

-- The reservation stays on the task's selected commit. Only the new worktree starts
-- at the reviewed snapshot head, which can include commits made by the parent.
CREATE VIEW rework_workspace_bindings AS
SELECT ri.id AS intent_id,ri.state AS intent_state,ri.updated_at AS reservation,
       ri.parent_attempt_id,ri.new_attempt_id,ri.snapshot_id,
       a.task_id,c.id AS claim_id,c.separate_workspace,parent.id AS parent_workspace_id,
       w.id AS workspace_id,w.repository_identity,w.path,w.base_revision,w.worktree_head,
       source.manifest_hash
FROM rework_intents ri
JOIN attempts a ON a.id=ri.new_attempt_id AND a.parent_attempt_id=ri.parent_attempt_id
JOIN attempts previous ON previous.id=ri.parent_attempt_id AND previous.task_id=a.task_id
JOIN tasks t ON t.id=a.task_id JOIN projects p ON p.id=t.project_id
JOIN claims c ON c.attempt_id=previous.id AND c.task_id=t.id AND c.state='running'
JOIN workspaces parent ON parent.attempt_id=previous.id AND parent.state='ready'
JOIN workspaces w ON w.attempt_id=a.id
JOIN snapshots source ON source.id=ri.snapshot_id AND source.attempt_id=previous.id
LEFT JOIN task_workspace_plans plan ON plan.task_id=t.id
WHERE previous.status='rework_staging' AND a.status='materialization_pending' AND c.parked_generation IS NULL
  AND c.repository_identity=p.repository_identity AND parent.repository_identity=c.repository_identity
  AND w.repository_identity=c.repository_identity AND (c.separate_workspace IS NULL OR c.separate_workspace=parent.id)
  AND parent.base_revision=previous.base_revision AND a.base_revision=previous.base_revision
  AND w.base_revision=a.base_revision AND w.worktree_head=source.snapshot_base
  AND (plan.reserved_base=a.base_revision OR (plan.task_id IS NULL AND a.base_revision=source.snapshot_base))
  AND source.complete=1 AND (source.kind='candidate' OR
       (source.kind='accepted' AND previous.accepted_snapshot_id=source.id AND previous.candidate_hash=source.manifest_hash))
  AND (NOT EXISTS(SELECT 1 FROM task_branch_owners WHERE attempt_id=previous.id)
       OR EXISTS(SELECT 1 FROM local_review_rounds r
         JOIN freeze_intents f ON f.id=r.freeze_id AND f.state='complete' AND f.result_snapshot_id=r.snapshot_id
         JOIN snapshots sealed ON sealed.id=r.snapshot_id AND sealed.attempt_id=previous.id
           AND sealed.workspace_id=parent.id AND sealed.kind='candidate' AND sealed.complete=1
         WHERE r.attempt_id=previous.id AND r.commit_oid=source.snapshot_base
           AND sealed.candidate_head=r.commit_oid AND sealed.manifest_hash=r.candidate_hash
           AND sealed.workspace_hash=r.candidate_hash AND r.candidate_hash=source.manifest_hash))
  AND ((source.workspace_id=parent.id AND source.workspace_hash=source.manifest_hash
        AND source.original_base=a.base_revision AND source.candidate_head=source.snapshot_base)
       OR (source.workspace_id IS NULL AND source.workspace_hash IS NULL
           AND source.original_base IS NULL AND source.candidate_head IS NULL))
  AND json_extract(source.manifest_json,'$.repository_identity')=w.repository_identity
  AND json_extract(source.manifest_json,'$.snapshot_base')=w.worktree_head
  AND ((json_extract(source.manifest_json,'$.schema')=2
        AND json_extract(source.manifest_json,'$.original_base')=a.base_revision
        AND json_extract(source.manifest_json,'$.candidate_head')=w.worktree_head)
       OR (json_extract(source.manifest_json,'$.schema')=1 AND w.worktree_head=w.base_revision))
  AND json_extract(w.policy_json,'$.lineage_snapshot_id')=source.id
  AND ((json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
        AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
        AND w.path!=parent.path AND w.path!=p.repository_path)
       OR (json_extract(w.policy_json,'$.workspace_mode')='main_checkout'
           AND json_extract(w.policy_json,'$.workspace_ownership')='borrowed_checkout'
           AND w.path=parent.path AND c.separate_workspace IS NULL));

CREATE TRIGGER preserve_workspace_reservation BEFORE UPDATE OF separate_workspace,repository_identity,attempt_id,task_id,state ON claims
WHEN ((NEW.separate_workspace IS NOT NULL OR OLD.separate_workspace IS NOT NULL)
      AND (NEW.repository_identity!=OLD.repository_identity OR NEW.task_id!=OLD.task_id
           OR ((NEW.attempt_id!=OLD.attempt_id OR NEW.separate_workspace IS NOT OLD.separate_workspace)
               AND NOT EXISTS (
                 -- Rework transfers the running claim only when publishing its exact child.
                 SELECT 1 FROM rework_workspace_bindings b
                 JOIN workspaces w ON w.id=b.workspace_id
                 JOIN workspaces parent ON parent.id=b.parent_workspace_id
                 WHERE OLD.state='running' AND NEW.state='running' AND b.claim_id=OLD.id AND NEW.id=OLD.id
                   AND b.intent_state='materializing' AND b.parent_attempt_id=OLD.attempt_id AND b.new_attempt_id=NEW.attempt_id
                   AND b.task_id=OLD.task_id AND parent.id=OLD.separate_workspace AND w.id=NEW.separate_workspace
                   AND w.repository_identity=OLD.repository_identity AND w.state='ready' AND w.path!=parent.path
                   AND json_extract(w.policy_json,'$.workspace_ownership')='owned_worktree'
                   AND json_extract(w.policy_json,'$.workspace_mode')='isolated_worktree'
                   AND NOT EXISTS (SELECT 1 FROM claims c JOIN workspaces other ON other.attempt_id=c.attempt_id
                                   WHERE other.path=w.path AND c.state IN ('reserved','launching','running','unknown','stopping'))
               ))))
  OR (OLD.state NOT IN ('reserved','launching','running','unknown','stopping')
      AND NEW.state IN ('reserved','launching','running','stopping')
      AND (NEW.separate_workspace IS NOT NULL OR EXISTS (
          SELECT 1 FROM occupied_claims WHERE repository_identity=NEW.repository_identity
          AND separate_workspace IS NOT NULL AND state IN ('reserved','launching','running','unknown','stopping'))))
BEGIN SELECT RAISE(ABORT,'workspace reservations cannot be reassigned'); END;

CREATE TRIGGER delivery_claim BEFORE INSERT ON claims
WHEN NEW.state IN ('reserved','launching','running')
 AND EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=NEW.repository_identity OR repository_identity IS NULL)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge first.'); END;

CREATE TRIGGER delivery_claim_resume BEFORE UPDATE OF state,repository_identity,attempt_id ON claims
WHEN NEW.state IN ('reserved','launching','running')
 AND EXISTS(SELECT 1 FROM delivery_holds WHERE repository_identity=NEW.repository_identity OR repository_identity IS NULL)
BEGIN SELECT RAISE(ABORT,'Resolve the pending publication or merge first.'); END;

CREATE TRIGGER state_revision_workspaces_insert AFTER INSERT ON workspaces
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workspaces_update AFTER UPDATE ON workspaces
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.repository_identity IS NOT NEW.repository_identity OR OLD.path IS NOT NEW.path
  OR OLD.base_revision IS NOT NEW.base_revision OR OLD.worktree_head IS NOT NEW.worktree_head
  OR OLD.policy_json IS NOT NEW.policy_json OR OLD.state IS NOT NEW.state
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workspaces_delete AFTER DELETE ON workspaces
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_snapshots_insert AFTER INSERT ON snapshots
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_snapshots_update AFTER UPDATE ON snapshots
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.kind IS NOT NEW.kind
  OR OLD.snapshot_base IS NOT NEW.snapshot_base OR OLD.manifest_hash IS NOT NEW.manifest_hash
  OR OLD.manifest_json IS NOT NEW.manifest_json OR OLD.complete IS NOT NEW.complete
  OR OLD.incomplete_reason IS NOT NEW.incomplete_reason OR OLD.created_at IS NOT NEW.created_at
  OR OLD.original_base IS NOT NEW.original_base OR OLD.candidate_head IS NOT NEW.candidate_head
  OR OLD.source_role_generation_id IS NOT NEW.source_role_generation_id
  OR OLD.source_settings_revision IS NOT NEW.source_settings_revision
  OR OLD.workspace_id IS NOT NEW.workspace_id OR OLD.workspace_hash IS NOT NEW.workspace_hash
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_snapshots_delete AFTER DELETE ON snapshots
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_freeze_intents_insert AFTER INSERT ON freeze_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_freeze_intents_update AFTER UPDATE ON freeze_intents
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.kind IS NOT NEW.kind
  OR OLD.source_role_generation_id IS NOT NEW.source_role_generation_id
  OR OLD.state IS NOT NEW.state OR OLD.result_snapshot_id IS NOT NEW.result_snapshot_id
  OR OLD.error IS NOT NEW.error OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_freeze_intents_delete AFTER DELETE ON freeze_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_scheduler_projects_insert AFTER INSERT ON scheduler_projects
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_scheduler_projects_update AFTER UPDATE ON scheduler_projects
WHEN OLD.project_id IS NOT NEW.project_id OR OLD.last_claimed_at IS NOT NEW.last_claimed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_scheduler_projects_delete AFTER DELETE ON scheduler_projects
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_definitions_insert AFTER INSERT ON workflow_definitions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_definitions_update AFTER UPDATE ON workflow_definitions
WHEN OLD.id IS NOT NEW.id OR OLD.family IS NOT NEW.family OR OLD.version IS NOT NEW.version
  OR OLD.content_hash IS NOT NEW.content_hash OR OLD.definition_text IS NOT NEW.definition_text
  OR OLD.evaluator_id IS NOT NEW.evaluator_id OR OLD.evaluator_revision IS NOT NEW.evaluator_revision
  OR OLD.result_schema_revision IS NOT NEW.result_schema_revision
  OR OLD.check_requirement IS NOT NEW.check_requirement OR OLD.provenance IS NOT NEW.provenance
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_definitions_delete AFTER DELETE ON workflow_definitions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_config_revisions_insert AFTER INSERT ON execution_config_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_config_revisions_update AFTER UPDATE ON execution_config_revisions
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id OR OLD.revision IS NOT NEW.revision
  OR OLD.config_json IS NOT NEW.config_json OR OLD.content_hash IS NOT NEW.content_hash
  OR OLD.approved_at IS NOT NEW.approved_at OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_config_revisions_delete AFTER DELETE ON execution_config_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_verification_checks_insert AFTER INSERT ON execution_verification_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_verification_checks_update AFTER UPDATE ON execution_verification_checks
WHEN OLD.id IS NOT NEW.id OR OLD.execution_config_revision_id IS NOT NEW.execution_config_revision_id
  OR OLD.check_key IS NOT NEW.check_key OR OLD.command_kind IS NOT NEW.command_kind
  OR OLD.executable IS NOT NEW.executable OR OLD.arguments_json IS NOT NEW.arguments_json
  OR OLD.shell_command IS NOT NEW.shell_command OR OLD.cwd IS NOT NEW.cwd
  OR OLD.timeout_seconds IS NOT NEW.timeout_seconds
  OR OLD.acceptance_rows_json IS NOT NEW.acceptance_rows_json
  OR OLD.relevant_inputs_json IS NOT NEW.relevant_inputs_json
  OR OLD.invalidation_json IS NOT NEW.invalidation_json OR OLD.original_text IS NOT NEW.original_text
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_execution_verification_checks_delete AFTER DELETE ON execution_verification_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_project_workflow_defaults_insert AFTER INSERT ON project_workflow_defaults
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_project_workflow_defaults_delete AFTER DELETE ON project_workflow_defaults
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_project_workflow_defaults_update AFTER UPDATE ON project_workflow_defaults
WHEN (OLD.project_id,OLD.family,OLD.definition_id,OLD.version,OLD.updated_at,OLD.preset)
IS NOT (NEW.project_id,NEW.family,NEW.definition_id,NEW.version,NEW.updated_at,NEW.preset)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_workflow_selections_insert AFTER INSERT ON task_workflow_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_workflow_selections_delete AFTER DELETE ON task_workflow_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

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

CREATE TRIGGER state_revision_workflow_run_bindings_insert AFTER INSERT ON workflow_run_bindings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_run_bindings_delete AFTER DELETE ON workflow_run_bindings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_run_bindings_update AFTER UPDATE ON workflow_run_bindings
WHEN (OLD.attempt_id, OLD.family, OLD.definition_id, OLD.definition_hash, OLD.definition_state,
      OLD.evaluator_revision, OLD.execution_config_revision_id, OLD.execution_config_hash,
      OLD.selection_hash, OLD.scope_hash, OLD.parent_attempt_id, OLD.source_snapshot_id, OLD.created_at,
      OLD.research_snapshot_id)
IS NOT (NEW.attempt_id, NEW.family, NEW.definition_id, NEW.definition_hash, NEW.definition_state,
      NEW.evaluator_revision, NEW.execution_config_revision_id, NEW.execution_config_hash,
      NEW.selection_hash, NEW.scope_hash, NEW.parent_attempt_id, NEW.source_snapshot_id, NEW.created_at,
      NEW.research_snapshot_id)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_check_selections_insert AFTER INSERT ON workflow_check_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_check_selections_update AFTER UPDATE ON workflow_check_selections
WHEN OLD.attempt_id IS NOT NEW.attempt_id OR OLD.revision IS NOT NEW.revision
  OR OLD.check_id IS NOT NEW.check_id OR OLD.selected_by IS NOT NEW.selected_by
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_check_selections_delete AFTER DELETE ON workflow_check_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_check_authorizations_insert AFTER INSERT ON workflow_check_authorizations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_check_authorizations_update AFTER UPDATE ON workflow_check_authorizations
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.check_id IS NOT NEW.check_id
  OR OLD.selected_revision IS NOT NEW.selected_revision
  OR OLD.exact_command_hash IS NOT NEW.exact_command_hash OR OLD.scope_hash IS NOT NEW.scope_hash
  OR OLD.decision IS NOT NEW.decision OR OLD.lifetime IS NOT NEW.lifetime
  OR OLD.created_at IS NOT NEW.created_at OR OLD.consumed_at IS NOT NEW.consumed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_check_authorizations_delete AFTER DELETE ON workflow_check_authorizations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_result_acceptances_insert AFTER INSERT ON workflow_result_acceptances
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_result_acceptances_update AFTER UPDATE ON workflow_result_acceptances
WHEN OLD.id IS NOT NEW.id OR OLD.result_binding_id IS NOT NEW.result_binding_id
  OR OLD.operation_id IS NOT NEW.operation_id OR OLD.request_hash IS NOT NEW.request_hash
  OR OLD.decision IS NOT NEW.decision OR OLD.expected_task_version IS NOT NEW.expected_task_version
  OR OLD.candidate_hash IS NOT NEW.candidate_hash OR OLD.definition_hash IS NOT NEW.definition_hash
  OR OLD.profile_binding_hash IS NOT NEW.profile_binding_hash
  OR OLD.criteria_hash IS NOT NEW.criteria_hash
  OR OLD.check_receipts_json IS NOT NEW.check_receipts_json OR OLD.feedback IS NOT NEW.feedback
  OR OLD.child_attempt_id IS NOT NEW.child_attempt_id OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_result_acceptances_delete AFTER DELETE ON workflow_result_acceptances
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_workflow_run_profiles_insert AFTER INSERT ON workflow_run_profiles BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_run_profiles_delete AFTER DELETE ON workflow_run_profiles BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_run_profiles_update AFTER UPDATE ON workflow_run_profiles
WHEN (OLD.attempt_id, OLD.slot_key, OLD.profile_revision_id, OLD.admission_id, OLD.policy_hash,
      OLD.session_contract, OLD.profile_hash, OLD.created_at)
IS NOT (NEW.attempt_id, NEW.slot_key, NEW.profile_revision_id, NEW.admission_id, NEW.policy_hash,
      NEW.session_contract, NEW.profile_hash, NEW.created_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_bindings_insert AFTER INSERT ON execution_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_bindings_delete AFTER DELETE ON execution_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_bindings_update AFTER UPDATE ON execution_bindings
WHEN (OLD.role_generation_id, OLD.attempt_id, OLD.slot_key, OLD.actor, OLD.policy_hash,
      OLD.session_contract, OLD.channel_operations_json, OLD.created_at)
IS NOT (NEW.role_generation_id, NEW.attempt_id, NEW.slot_key, NEW.actor, NEW.policy_hash,
      NEW.session_contract, NEW.channel_operations_json, NEW.created_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_result_bindings_insert AFTER INSERT ON workflow_result_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_result_bindings_delete AFTER DELETE ON workflow_result_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_workflow_result_bindings_update AFTER UPDATE ON workflow_result_bindings
WHEN (OLD.id, OLD.attempt_id, OLD.role_result_id, OLD.role_generation_id, OLD.session_id,
      OLD.transcript_epoch, OLD.criteria_hash, OLD.evidence_hash, OLD.profile_binding_hash,
      OLD.selected_check_revision, OLD.snapshot_id, OLD.candidate_hash, OLD.state, OLD.state_reason,
      OLD.created_at, OLD.updated_at)
IS NOT (NEW.id, NEW.attempt_id, NEW.role_result_id, NEW.role_generation_id, NEW.session_id,
      NEW.transcript_epoch, NEW.criteria_hash, NEW.evidence_hash, NEW.profile_binding_hash,
      NEW.selected_check_revision, NEW.snapshot_id, NEW.candidate_hash, NEW.state, NEW.state_reason,
      NEW.created_at, NEW.updated_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_insert AFTER INSERT ON workflow_execution_boundaries
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_update AFTER UPDATE ON workflow_execution_boundaries
WHEN OLD.id IS NOT NEW.id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.process_identity_hash IS NOT NEW.process_identity_hash
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.kind IS NOT NEW.kind OR OLD.observed_at IS NOT NEW.observed_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_delete AFTER DELETE ON workflow_execution_boundaries
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_conflict_insert AFTER INSERT ON workflow_execution_boundary_conflicts
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_conflict_update AFTER UPDATE ON workflow_execution_boundary_conflicts
WHEN OLD.boundary_id IS NOT NEW.boundary_id OR OLD.fact_hash IS NOT NEW.fact_hash
  OR OLD.observed_at IS NOT NEW.observed_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_execution_boundary_conflict_delete AFTER DELETE ON workflow_execution_boundary_conflicts
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_agent_profiles_insert AFTER INSERT ON agent_profiles
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_agent_profiles_update AFTER UPDATE ON agent_profiles
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.display_name IS NOT NEW.display_name OR OLD.current_revision_id IS NOT NEW.current_revision_id
  OR OLD.version IS NOT NEW.version OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_agent_profiles_delete AFTER DELETE ON agent_profiles
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_agent_profile_revisions_insert AFTER INSERT ON agent_profile_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_agent_profile_revisions_update AFTER UPDATE ON agent_profile_revisions
WHEN (OLD.id, OLD.profile_id, OLD.revision, OLD.provider, OLD.adapter_id, OLD.adapter_hash, OLD.model,
      OLD.effort, OLD.instructions_text, OLD.instructions_hash, OLD.policy_id, OLD.policy_revision,
      OLD.policy_hash, OLD.authority, OLD.session_contract, OLD.profile_hash, OLD.created_at, OLD.purpose)
IS NOT (NEW.id, NEW.profile_id, NEW.revision, NEW.provider, NEW.adapter_id, NEW.adapter_hash, NEW.model,
      NEW.effort, NEW.instructions_text, NEW.instructions_hash, NEW.policy_id, NEW.policy_revision,
      NEW.policy_hash, NEW.authority, NEW.session_contract, NEW.profile_hash, NEW.created_at, NEW.purpose)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_agent_profile_revisions_delete AFTER DELETE ON agent_profile_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_first_use_bindings_insert AFTER INSERT ON first_use_bindings
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_first_use_bindings_update AFTER UPDATE ON first_use_bindings
WHEN (OLD.id,OLD.project_id,OLD.task_id,OLD.setup_operation_id,OLD.config_revision_id,
      OLD.execution_config_revision_id,OLD.configuration_hash,OLD.role,OLD.provider,
      OLD.executable_version,OLD.executable_sha256,OLD.signed_mapping_hash,OLD.capability_key,
      OLD.capability_identity_json,OLD.profile_hash,OLD.adapter_hash,OLD.permission_policy,
      OLD.workspace_mode,OLD.preflight_revision,OLD.preflight_json,OLD.observed_at,
      OLD.invalidated_at,OLD.invalidation_reason)
IS NOT (NEW.id,NEW.project_id,NEW.task_id,NEW.setup_operation_id,NEW.config_revision_id,
      NEW.execution_config_revision_id,NEW.configuration_hash,NEW.role,NEW.provider,
      NEW.executable_version,NEW.executable_sha256,NEW.signed_mapping_hash,NEW.capability_key,
      NEW.capability_identity_json,NEW.profile_hash,NEW.adapter_hash,NEW.permission_policy,
      NEW.workspace_mode,NEW.preflight_revision,NEW.preflight_json,NEW.observed_at,
      NEW.invalidated_at,NEW.invalidation_reason)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_first_use_bindings_delete AFTER DELETE ON first_use_bindings
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_first_use_observations_insert AFTER INSERT ON first_use_observations
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_first_use_observations_update AFTER UPDATE ON first_use_observations
WHEN (OLD.binding_id,OLD.session_id,OLD.transcript_epoch,OLD.outcome,OLD.observation_json,OLD.observed_at)
IS NOT (NEW.binding_id,NEW.session_id,NEW.transcript_epoch,NEW.outcome,NEW.observation_json,NEW.observed_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;
CREATE TRIGGER state_revision_first_use_observations_delete AFTER DELETE ON first_use_observations
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_profile_admissions_insert AFTER INSERT ON profile_admissions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_profile_admissions_update AFTER UPDATE ON profile_admissions
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.profile_revision_id IS NOT NEW.profile_revision_id
  OR OLD.execution_config_revision_id IS NOT NEW.execution_config_revision_id
  OR OLD.policy_hash IS NOT NEW.policy_hash OR OLD.adapter_hash IS NOT NEW.adapter_hash
  OR OLD.session_contract IS NOT NEW.session_contract OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.proof_hash IS NOT NEW.proof_hash OR OLD.prepared_scope_hash IS NOT NEW.prepared_scope_hash
  OR OLD.first_use_id IS NOT NEW.first_use_id
  OR OLD.pending_proof_revision IS NOT NEW.pending_proof_revision
  OR OLD.probe_task_id IS NOT NEW.probe_task_id
  OR OLD.state IS NOT NEW.state OR OLD.state_reason IS NOT NEW.state_reason
  OR OLD.activated_at IS NOT NEW.activated_at OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_profile_admissions_delete AFTER DELETE ON profile_admissions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_capabilities_insert AFTER INSERT ON capabilities
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_capabilities_update AFTER UPDATE ON capabilities
WHEN OLD.id IS NOT NEW.id OR OLD.provider IS NOT NEW.provider
  OR OLD.executable_version IS NOT NEW.executable_version OR OLD.role IS NOT NEW.role
  OR OLD.mode IS NOT NEW.mode OR OLD.config_hash IS NOT NEW.config_hash
  OR OLD.status IS NOT NEW.status OR OLD.evidence_reference IS NOT NEW.evidence_reference
  OR OLD.gaps_json IS NOT NEW.gaps_json OR OLD.checked_at IS NOT NEW.checked_at
  OR OLD.hook_hash IS NOT NEW.hook_hash OR OLD.proof_json IS NOT NEW.proof_json
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_capabilities_delete AFTER DELETE ON capabilities
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_project_profile_sets_insert AFTER INSERT ON project_profile_sets
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_profile_sets_update AFTER UPDATE ON project_profile_sets
WHEN OLD.id IS NOT NEW.id
  OR OLD.project_id IS NOT NEW.project_id
  OR OLD.name IS NOT NEW.name
  OR OLD.current_revision IS NOT NEW.current_revision
  OR OLD.version IS NOT NEW.version
  OR OLD.archived_at IS NOT NEW.archived_at
  OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_profile_sets_delete AFTER DELETE ON project_profile_sets
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_profile_set_revisions_insert AFTER INSERT ON project_profile_set_revisions
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_profile_set_revisions_update AFTER UPDATE ON project_profile_set_revisions
WHEN OLD.id IS NOT NEW.id
  OR OLD.profile_set_id IS NOT NEW.profile_set_id
  OR OLD.revision IS NOT NEW.revision
  OR OLD.roles_json IS NOT NEW.roles_json
  OR OLD.config_revision_id IS NOT NEW.config_revision_id
  OR OLD.configuration_hash IS NOT NEW.configuration_hash
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_project_profile_set_revisions_delete AFTER DELETE ON project_profile_set_revisions
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_provider_validation_batches_insert AFTER INSERT ON provider_validation_batches
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_validation_batches_update AFTER UPDATE ON provider_validation_batches
WHEN OLD.id IS NOT NEW.id OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.request_hash IS NOT NEW.request_hash OR OLD.preview_hash IS NOT NEW.preview_hash
  OR OLD.selection_json IS NOT NEW.selection_json OR OLD.max_fresh_calls IS NOT NEW.max_fresh_calls
  OR OLD.native_calls_authorized IS NOT NEW.native_calls_authorized OR OLD.state IS NOT NEW.state
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.finished_at IS NOT NEW.finished_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_validation_batches_delete AFTER DELETE ON provider_validation_batches
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_validation_invocations_insert AFTER INSERT ON provider_validation_invocations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_validation_invocations_update AFTER UPDATE ON provider_validation_invocations
WHEN OLD.id IS NOT NEW.id OR OLD.batch_id IS NOT NEW.batch_id OR OLD.ordinal IS NOT NEW.ordinal
  OR OLD.provider IS NOT NEW.provider OR OLD.model IS NOT NEW.model OR OLD.effort IS NOT NEW.effort
  OR OLD.evidence_key IS NOT NEW.evidence_key OR OLD.scope_root IS NOT NEW.scope_root
  OR OLD.nonce_hash IS NOT NEW.nonce_hash OR OLD.state IS NOT NEW.state
  OR OLD.failure_reason IS NOT NEW.failure_reason OR OLD.result_hash IS NOT NEW.result_hash
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.finished_at IS NOT NEW.finished_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_validation_invocations_delete AFTER DELETE ON provider_validation_invocations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_observations_insert AFTER INSERT ON provider_observations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_observations_update AFTER UPDATE ON provider_observations
WHEN OLD.id IS NOT NEW.id OR OLD.batch_id IS NOT NEW.batch_id
  OR OLD.invocation_id IS NOT NEW.invocation_id OR OLD.provider IS NOT NEW.provider
  OR OLD.kind IS NOT NEW.kind OR OLD.evidence_key IS NOT NEW.evidence_key
  OR OLD.identity_key IS NOT NEW.identity_key
  OR OLD.executable_path IS NOT NEW.executable_path
  OR OLD.executable_fingerprint_hash IS NOT NEW.executable_fingerprint_hash
  OR OLD.executable_version IS NOT NEW.executable_version OR OLD.adapter_id IS NOT NEW.adapter_id
  OR OLD.adapter_mode IS NOT NEW.adapter_mode OR OLD.account_identity IS NOT NEW.account_identity
  OR OLD.account_identity_state IS NOT NEW.account_identity_state
  OR OLD.config_identity_hash IS NOT NEW.config_identity_hash OR OLD.model IS NOT NEW.model
  OR OLD.effort IS NOT NEW.effort OR OLD.outcome IS NOT NEW.outcome OR OLD.reason IS NOT NEW.reason
  OR OLD.detail_json IS NOT NEW.detail_json OR OLD.observed_at IS NOT NEW.observed_at
  OR OLD.expires_at IS NOT NEW.expires_at OR OLD.invalidated_at IS NOT NEW.invalidated_at
  OR OLD.invalidation_reason IS NOT NEW.invalidation_reason
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_observations_delete AFTER DELETE ON provider_observations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_failure_holds_insert AFTER INSERT ON provider_failure_holds
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_failure_holds_update AFTER UPDATE ON provider_failure_holds
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.session_id IS NOT NEW.session_id OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.accepted_hook_event_id IS NOT NEW.accepted_hook_event_id
  OR OLD.source IS NOT NEW.source
  OR OLD.failure_hook_event_id IS NOT NEW.failure_hook_event_id
  OR OLD.history_observation_id IS NOT NEW.history_observation_id
  OR OLD.failure_kind IS NOT NEW.failure_kind OR OLD.attribution IS NOT NEW.attribution
  OR OLD.created_at IS NOT NEW.created_at OR OLD.expires_at IS NOT NEW.expires_at
  OR OLD.state IS NOT NEW.state OR OLD.resolved_at IS NOT NEW.resolved_at
  OR OLD.resolution_kind IS NOT NEW.resolution_kind OR OLD.resolution_ref IS NOT NEW.resolution_ref
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_provider_failure_holds_delete AFTER DELETE ON provider_failure_holds
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_codex_usage_insert AFTER INSERT ON codex_usage_observations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_codex_usage_update AFTER UPDATE ON codex_usage_observations
WHEN OLD.provider IS NOT NEW.provider OR OLD.native_thread_id IS NOT NEW.native_thread_id
  OR OLD.native_turn_id IS NOT NEW.native_turn_id OR OLD.response_id IS NOT NEW.response_id
  OR OLD.task_id IS NOT NEW.task_id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch OR OLD.invocation_start IS NOT NEW.invocation_start
  OR OLD.accepted_hook_event_id IS NOT NEW.accepted_hook_event_id
  OR OLD.input_tokens IS NOT NEW.input_tokens OR OLD.cached_input_tokens IS NOT NEW.cached_input_tokens
  OR OLD.cache_write_input_tokens IS NOT NEW.cache_write_input_tokens
  OR OLD.output_tokens IS NOT NEW.output_tokens OR OLD.reasoning_output_tokens IS NOT NEW.reasoning_output_tokens
  OR OLD.total_tokens IS NOT NEW.total_tokens OR OLD.source_version IS NOT NEW.source_version
  OR OLD.contract_revision IS NOT NEW.contract_revision OR OLD.source_identity_json IS NOT NEW.source_identity_json
  OR OLD.received_at IS NOT NEW.received_at OR OLD.invalid IS NOT NEW.invalid
  OR OLD.conflict_owners_json IS NOT NEW.conflict_owners_json
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_codex_usage_delete AFTER DELETE ON codex_usage_observations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_project_state_insert AFTER INSERT ON trip_project_state
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_project_state_update AFTER UPDATE ON trip_project_state
WHEN OLD.project_id IS NOT NEW.project_id OR OLD.readiness IS NOT NEW.readiness
  OR OLD.reason IS NOT NEW.reason OR OLD.detected_installation IS NOT NEW.detected_installation
  OR OLD.detected_json IS NOT NEW.detected_json
  OR OLD.setup_operation_id IS NOT NEW.setup_operation_id
  OR OLD.active_config_revision_id IS NOT NEW.active_config_revision_id
  OR OLD.workflow_id IS NOT NEW.workflow_id OR OLD.package_version IS NOT NEW.package_version
  OR OLD.upstream_source_hash IS NOT NEW.upstream_source_hash
  OR OLD.overlay_hash IS NOT NEW.overlay_hash OR OLD.manifest_hash IS NOT NEW.manifest_hash
  OR OLD.activated_at IS NOT NEW.activated_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_project_state_delete AFTER DELETE ON trip_project_state
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_config_revisions_insert AFTER INSERT ON trip_config_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_config_revisions_update AFTER UPDATE ON trip_config_revisions
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.revision IS NOT NEW.revision OR OLD.state IS NOT NEW.state
  OR OLD.config_json IS NOT NEW.config_json OR OLD.adapters_json IS NOT NEW.adapters_json
  OR OLD.preflight_json IS NOT NEW.preflight_json
  OR OLD.verification_json IS NOT NEW.verification_json
  OR OLD.source_hash IS NOT NEW.source_hash OR OLD.overlay_hash IS NOT NEW.overlay_hash
  OR OLD.configuration_hash IS NOT NEW.configuration_hash
  OR OLD.created_at IS NOT NEW.created_at OR OLD.activated_at IS NOT NEW.activated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_config_revisions_delete AFTER DELETE ON trip_config_revisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_operations_insert AFTER INSERT ON trip_setup_operations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_operations_update AFTER UPDATE ON trip_setup_operations
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.fixture_project_id IS NOT NEW.fixture_project_id
  OR OLD.validation_task_id IS NOT NEW.validation_task_id
  OR OLD.discovery_attempt_id IS NOT NEW.discovery_attempt_id
  OR OLD.probe_attempt_id IS NOT NEW.probe_attempt_id OR OLD.state IS NOT NEW.state
  OR OLD.target_inventory_json IS NOT NEW.target_inventory_json
  OR OLD.guidance_base_revision IS NOT NEW.guidance_base_revision
  OR OLD.guidance_hash IS NOT NEW.guidance_hash
  OR OLD.proposal_json IS NOT NEW.proposal_json OR OLD.proposal_hash IS NOT NEW.proposal_hash
  OR OLD.selected_profiles_hash IS NOT NEW.selected_profiles_hash
  OR OLD.probe_authorized_at IS NOT NEW.probe_authorized_at
  OR OLD.install_authorized_at IS NOT NEW.install_authorized_at
  OR OLD.approved_preimages_hash IS NOT NEW.approved_preimages_hash
  OR OLD.error IS NOT NEW.error OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.final_source_set_hash IS NOT NEW.final_source_set_hash
  OR OLD.approved_source_set_hash IS NOT NEW.approved_source_set_hash
  OR OLD.finalized_at IS NOT NEW.finalized_at
  OR OLD.supersedes_setup_operation_id IS NOT NEW.supersedes_setup_operation_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_operations_delete AFTER DELETE ON trip_setup_operations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_permits_insert AFTER INSERT ON trip_setup_permits
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_permits_update AFTER UPDATE ON trip_setup_permits
WHEN OLD.id IS NOT NEW.id OR OLD.setup_operation_id IS NOT NEW.setup_operation_id
  OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.fixture_project_id IS NOT NEW.fixture_project_id
  OR OLD.fixture_repository_identity IS NOT NEW.fixture_repository_identity
  OR OLD.role IS NOT NEW.role OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.settings_revision IS NOT NEW.settings_revision OR OLD.purpose IS NOT NEW.purpose
  OR OLD.approved_action IS NOT NEW.approved_action OR OLD.nonce IS NOT NEW.nonce
  OR OLD.state IS NOT NEW.state OR OLD.created_at IS NOT NEW.created_at
  OR OLD.consumed_at IS NOT NEW.consumed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_permits_delete AFTER DELETE ON trip_setup_permits
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_profile_selections_insert AFTER INSERT ON trip_setup_profile_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_profile_selections_update AFTER UPDATE ON trip_setup_profile_selections
WHEN OLD.setup_operation_id IS NOT NEW.setup_operation_id OR OLD.role IS NOT NEW.role
  OR OLD.selection_state IS NOT NEW.selection_state OR OLD.profile_json IS NOT NEW.profile_json
  OR OLD.profile_hash IS NOT NEW.profile_hash OR OLD.selected_at IS NOT NEW.selected_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_profile_selections_delete AFTER DELETE ON trip_setup_profile_selections
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_preflight_receipts_insert AFTER INSERT ON trip_preflight_receipts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_preflight_receipts_update AFTER UPDATE ON trip_preflight_receipts
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.setup_operation_id IS NOT NEW.setup_operation_id
  OR OLD.profile_id IS NOT NEW.profile_id OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.provider IS NOT NEW.provider OR OLD.role IS NOT NEW.role
  OR OLD.authority IS NOT NEW.authority OR OLD.session_mode IS NOT NEW.session_mode
  OR OLD.generation_id IS NOT NEW.generation_id OR OLD.result IS NOT NEW.result
  OR OLD.model_evidence IS NOT NEW.model_evidence OR OLD.evidence_json IS NOT NEW.evidence_json
  OR OLD.created_at IS NOT NEW.created_at OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.capability_identity_json IS NOT NEW.capability_identity_json
  OR OLD.adapter_hash IS NOT NEW.adapter_hash
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_preflight_receipts_delete AFTER DELETE ON trip_preflight_receipts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_frozen_install_files_insert AFTER INSERT ON trip_frozen_install_files
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_frozen_install_files_update AFTER UPDATE ON trip_frozen_install_files
WHEN OLD.setup_operation_id IS NOT NEW.setup_operation_id
  OR OLD.relative_path IS NOT NEW.relative_path OR OLD.source_hash IS NOT NEW.source_hash
  OR OLD.preimage_hash IS NOT NEW.preimage_hash OR OLD.source_bytes IS NOT NEW.source_bytes
  OR OLD.preimage_bytes IS NOT NEW.preimage_bytes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_frozen_install_files_delete AFTER DELETE ON trip_frozen_install_files
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_proof_reuse_insert AFTER INSERT ON trip_setup_proof_reuse
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_proof_reuse_update AFTER UPDATE ON trip_setup_proof_reuse
WHEN OLD.setup_operation_id IS NOT NEW.setup_operation_id OR OLD.role IS NOT NEW.role
  OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.source_receipt_id IS NOT NEW.source_receipt_id
  OR OLD.approved_at IS NOT NEW.approved_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_setup_proof_reuse_delete AFTER DELETE ON trip_setup_proof_reuse
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_task_profile_activations_insert AFTER INSERT ON trip_task_profile_activations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_task_profile_activations_update AFTER UPDATE ON trip_task_profile_activations
WHEN OLD.id IS NOT NEW.id OR OLD.task_id IS NOT NEW.task_id OR OLD.role IS NOT NEW.role
  OR OLD.settings_id IS NOT NEW.settings_id
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.profile_json IS NOT NEW.profile_json OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.project_config_revision_id IS NOT NEW.project_config_revision_id
  OR OLD.project_configuration_hash IS NOT NEW.project_configuration_hash
  OR OLD.adapter_name IS NOT NEW.adapter_name OR OLD.adapter_hash IS NOT NEW.adapter_hash
  OR OLD.capability_id IS NOT NEW.capability_id OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.first_use_id IS NOT NEW.first_use_id
  OR OLD.capability_proof_hash IS NOT NEW.capability_proof_hash
  OR OLD.activated_at IS NOT NEW.activated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_task_profile_activations_delete AFTER DELETE ON trip_task_profile_activations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_attempt_profiles_insert AFTER INSERT ON trip_attempt_profiles
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_attempt_profiles_update AFTER UPDATE ON trip_attempt_profiles
WHEN OLD.attempt_id IS NOT NEW.attempt_id OR OLD.role IS NOT NEW.role
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.activation_id IS NOT NEW.activation_id OR OLD.source IS NOT NEW.source
  OR OLD.profile_json IS NOT NEW.profile_json OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.project_config_revision_id IS NOT NEW.project_config_revision_id
  OR OLD.project_configuration_hash IS NOT NEW.project_configuration_hash
  OR OLD.adapter_name IS NOT NEW.adapter_name OR OLD.adapter_hash IS NOT NEW.adapter_hash
  OR OLD.capability_id IS NOT NEW.capability_id OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.first_use_id IS NOT NEW.first_use_id
  OR OLD.capability_proof_hash IS NOT NEW.capability_proof_hash
  OR OLD.bound_at IS NOT NEW.bound_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_attempt_profiles_delete AFTER DELETE ON trip_attempt_profiles
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_admissions_insert AFTER INSERT ON trip_runtime_admissions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_admissions_update AFTER UPDATE ON trip_runtime_admissions
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.task_id IS NOT NEW.task_id OR OLD.scope_hash IS NOT NEW.scope_hash
  OR OLD.state IS NOT NEW.state OR OLD.fresh_call_count IS NOT NEW.fresh_call_count
  OR OLD.authorized_at IS NOT NEW.authorized_at OR OLD.failure_reason IS NOT NEW.failure_reason
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_admissions_delete AFTER DELETE ON trip_runtime_admissions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_probes_insert AFTER INSERT ON trip_runtime_probes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_probes_update AFTER UPDATE ON trip_runtime_probes
WHEN OLD.admission_id IS NOT NEW.admission_id OR OLD.role IS NOT NEW.role
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.launch_config_json IS NOT NEW.launch_config_json
  OR OLD.profile_json IS NOT NEW.profile_json OR OLD.profile_hash IS NOT NEW.profile_hash
  OR OLD.project_config_revision_id IS NOT NEW.project_config_revision_id
  OR OLD.project_configuration_hash IS NOT NEW.project_configuration_hash
  OR OLD.adapter_name IS NOT NEW.adapter_name OR OLD.adapter_hash IS NOT NEW.adapter_hash
  OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.capability_identity_json IS NOT NEW.capability_identity_json
  OR OLD.fixture_project_id IS NOT NEW.fixture_project_id
  OR OLD.fixture_repository_identity IS NOT NEW.fixture_repository_identity
  OR OLD.fixture_root IS NOT NEW.fixture_root OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.workspace_path IS NOT NEW.workspace_path
  OR OLD.service_sentinel_path IS NOT NEW.service_sentinel_path
  OR OLD.control_socket_path IS NOT NEW.control_socket_path OR OLD.nonce IS NOT NEW.nonce
  OR OLD.state IS NOT NEW.state OR OLD.session_id IS NOT NEW.session_id
  OR OLD.capability_id IS NOT NEW.capability_id OR OLD.failure_reason IS NOT NEW.failure_reason
  OR OLD.published_at IS NOT NEW.published_at OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at OR OLD.cmux_socket_path IS NOT NEW.cmux_socket_path
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_runtime_probes_delete AFTER DELETE ON trip_runtime_probes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_structured_plans_insert AFTER INSERT ON trip_structured_plans
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_structured_plans_update AFTER UPDATE ON trip_structured_plans
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.plan_hash IS NOT NEW.plan_hash OR OLD.plan_json IS NOT NEW.plan_json
  OR OLD.workflow_id IS NOT NEW.workflow_id
  OR OLD.profile_revision_id IS NOT NEW.profile_revision_id
  OR OLD.criteria_hash IS NOT NEW.criteria_hash
  OR OLD.verification_hash IS NOT NEW.verification_hash
  OR OLD.ownership_hash IS NOT NEW.ownership_hash
  OR OLD.conformance_hash IS NOT NEW.conformance_hash
  OR OLD.explorer_decision_id IS NOT NEW.explorer_decision_id
  OR OLD.review_request_id IS NOT NEW.review_request_id
  OR OLD.reviewed_at IS NOT NEW.reviewed_at OR OLD.approved_at IS NOT NEW.approved_at
  OR OLD.implementation_authorized_at IS NOT NEW.implementation_authorized_at
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_structured_plans_delete AFTER DELETE ON trip_structured_plans
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_decisions_insert AFTER INSERT ON trip_explorer_decisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_decisions_update AFTER UPDATE ON trip_explorer_decisions
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.stage IS NOT NEW.stage
  OR OLD.census_json IS NOT NEW.census_json OR OLD.trigger IS NOT NEW.trigger
  OR OLD.activated IS NOT NEW.activated OR OLD.limits_json IS NOT NEW.limits_json
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.candidate_hash IS NOT NEW.candidate_hash OR OLD.outcome_json IS NOT NEW.outcome_json
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_decisions_delete AFTER DELETE ON trip_explorer_decisions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_extensions_insert AFTER INSERT ON trip_explorer_extensions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_extensions_update AFTER UPDATE ON trip_explorer_extensions
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.stage IS NOT NEW.stage
  OR OLD.justification IS NOT NEW.justification OR OLD.authorized_at IS NOT NEW.authorized_at
  OR OLD.consumed_at IS NOT NEW.consumed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_explorer_extensions_delete AFTER DELETE ON trip_explorer_extensions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_implementation_lanes_insert AFTER INSERT ON implementation_lanes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_implementation_lanes_update AFTER UPDATE ON implementation_lanes
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.lane_key IS NOT NEW.lane_key OR OLD.owned_paths_json IS NOT NEW.owned_paths_json
  OR OLD.shared_paths_json IS NOT NEW.shared_paths_json
  OR OLD.protected_paths_json IS NOT NEW.protected_paths_json
  OR OLD.dependencies_json IS NOT NEW.dependencies_json
  OR OLD.source_hashes_json IS NOT NEW.source_hashes_json
  OR OLD.frozen_seams_hash IS NOT NEW.frozen_seams_hash OR OLD.required IS NOT NEW.required
  OR OLD.state IS NOT NEW.state
  OR OLD.admitted_by_generation_id IS NOT NEW.admitted_by_generation_id
  OR OLD.yielded_at IS NOT NEW.yielded_at OR OLD.receipt_json IS NOT NEW.receipt_json
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_implementation_lanes_delete AFTER DELETE ON implementation_lanes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_lane_generations_insert AFTER INSERT ON lane_generations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_lane_generations_update AFTER UPDATE ON lane_generations
WHEN OLD.lane_id IS NOT NEW.lane_id
  OR OLD.effective_generation_id IS NOT NEW.effective_generation_id
  OR OLD.pending_settings_revision IS NOT NEW.pending_settings_revision
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_lane_generations_delete AFTER DELETE ON lane_generations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_integration_requests_insert AFTER INSERT ON trip_integration_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_integration_requests_update AFTER UPDATE ON trip_integration_requests
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.capsule_json IS NOT NEW.capsule_json
  OR OLD.requested_by_generation_id IS NOT NEW.requested_by_generation_id
  OR OLD.state IS NOT NEW.state OR OLD.created_at IS NOT NEW.created_at
  OR OLD.dispatched_at IS NOT NEW.dispatched_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_integration_requests_delete AFTER DELETE ON trip_integration_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_verification_checks_insert AFTER INSERT ON trip_verification_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_verification_checks_update AFTER UPDATE ON trip_verification_checks
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.config_revision_id IS NOT NEW.config_revision_id OR OLD.check_key IS NOT NEW.check_key
  OR OLD.category IS NOT NEW.category OR OLD.command_kind IS NOT NEW.command_kind
  OR OLD.executable IS NOT NEW.executable OR OLD.arguments_json IS NOT NEW.arguments_json
  OR OLD.shell_command IS NOT NEW.shell_command OR OLD.cwd IS NOT NEW.cwd
  OR OLD.timeout_seconds IS NOT NEW.timeout_seconds
  OR OLD.acceptance_rows_json IS NOT NEW.acceptance_rows_json
  OR OLD.relevant_inputs_json IS NOT NEW.relevant_inputs_json
  OR OLD.invalidation_json IS NOT NEW.invalidation_json
  OR OLD.original_text IS NOT NEW.original_text OR OLD.enabled IS NOT NEW.enabled
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_verification_checks_delete AFTER DELETE ON trip_verification_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_selected_checks_insert AFTER INSERT ON trip_selected_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_selected_checks_update AFTER UPDATE ON trip_selected_checks
WHEN OLD.attempt_id IS NOT NEW.attempt_id OR OLD.revision IS NOT NEW.revision
  OR OLD.check_id IS NOT NEW.check_id OR OLD.required IS NOT NEW.required
  OR OLD.selected_by_generation_id IS NOT NEW.selected_by_generation_id
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_selected_checks_delete AFTER DELETE ON trip_selected_checks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_authorizations_insert AFTER INSERT ON trip_check_authorizations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_authorizations_update AFTER UPDATE ON trip_check_authorizations
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.check_id IS NOT NEW.check_id OR OLD.selected_revision IS NOT NEW.selected_revision
  OR OLD.exact_command_hash IS NOT NEW.exact_command_hash
  OR OLD.scope_hash IS NOT NEW.scope_hash OR OLD.decision IS NOT NEW.decision
  OR OLD.lifetime IS NOT NEW.lifetime OR OLD.created_at IS NOT NEW.created_at
  OR OLD.consumed_at IS NOT NEW.consumed_at OR OLD.matching_rule_id IS NOT NEW.matching_rule_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_authorizations_delete AFTER DELETE ON trip_check_authorizations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_conformance_receipts_insert AFTER INSERT ON trip_conformance_receipts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_conformance_receipts_update AFTER UPDATE ON trip_conformance_receipts
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.revision IS NOT NEW.revision OR OLD.candidate_hash IS NOT NEW.candidate_hash
  OR OLD.config_hash IS NOT NEW.config_hash OR OLD.acceptance_json IS NOT NEW.acceptance_json
  OR OLD.ownership_json IS NOT NEW.ownership_json
  OR OLD.documentation_json IS NOT NEW.documentation_json
  OR OLD.test_policy_json IS NOT NEW.test_policy_json
  OR OLD.readability_json IS NOT NEW.readability_json
  OR OLD.submitted_by_generation_id IS NOT NEW.submitted_by_generation_id
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_conformance_receipts_delete AFTER DELETE ON trip_conformance_receipts
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_permission_rules_insert AFTER INSERT ON trip_check_permission_rules
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_permission_rules_update AFTER UPDATE ON trip_check_permission_rules
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
  OR OLD.source IS NOT NEW.source OR OLD.registered_root IS NOT NEW.registered_root
  OR OLD.repository_identity IS NOT NEW.repository_identity
  OR OLD.executable_kind IS NOT NEW.executable_kind
  OR OLD.executable_value IS NOT NEW.executable_value
  OR OLD.display_family IS NOT NEW.display_family OR OLD.created_by IS NOT NEW.created_by
  OR OLD.created_at IS NOT NEW.created_at OR OLD.revoked_at IS NOT NEW.revoked_at
  OR OLD.revoked_by IS NOT NEW.revoked_by OR OLD.revoke_reason IS NOT NEW.revoke_reason
  OR OLD.last_used_at IS NOT NEW.last_used_at OR OLD.use_count IS NOT NEW.use_count
  OR OLD.revision IS NOT NEW.revision
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_trip_check_permission_rules_delete AFTER DELETE ON trip_check_permission_rules
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_settings_insert AFTER INSERT ON role_settings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_settings_update AFTER UPDATE ON role_settings
WHEN OLD.id IS NOT NEW.id OR OLD.task_id IS NOT NEW.task_id OR OLD.role IS NOT NEW.role
  OR OLD.revision IS NOT NEW.revision OR OLD.config_json IS NOT NEW.config_json
  OR OLD.effective_generation_id IS NOT NEW.effective_generation_id
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_settings_delete AFTER DELETE ON role_settings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_generations_insert AFTER INSERT ON role_generations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_generations_update AFTER UPDATE ON role_generations
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.role IS NOT NEW.role
  OR OLD.provider IS NOT NEW.provider OR OLD.generation IS NOT NEW.generation
  OR OLD.config_revision IS NOT NEW.config_revision OR OLD.status IS NOT NEW.status
  OR OLD.authority_generation IS NOT NEW.authority_generation
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.lane_id IS NOT NEW.lane_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_generations_delete AFTER DELETE ON role_generations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_credentials_insert AFTER INSERT ON role_credentials
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_credentials_update AFTER UPDATE ON role_credentials
WHEN OLD.id IS NOT NEW.id OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.token_hash IS NOT NEW.token_hash OR OLD.permissions_json IS NOT NEW.permissions_json
  OR OLD.revoked_at IS NOT NEW.revoked_at OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_credentials_delete AFTER DELETE ON role_credentials
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_results_insert AFTER INSERT ON role_results
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_results_update AFTER UPDATE ON role_results
WHEN OLD.id IS NOT NEW.id OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.outcome IS NOT NEW.outcome
  OR OLD.summary IS NOT NEW.summary OR OLD.evidence_json IS NOT NEW.evidence_json
  OR OLD.metadata_json IS NOT NEW.metadata_json OR OLD.created_at IS NOT NEW.created_at
  OR OLD.consumed_at IS NOT NEW.consumed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_results_delete AFTER DELETE ON role_results
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER ledger_assessment AFTER INSERT ON role_results BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,attempt_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'assessment',NEW.id,t.id,a.id,NEW.created_at
    FROM role_generations g JOIN attempts a ON a.id=g.attempt_id JOIN tasks t ON t.id=a.task_id
    WHERE g.id=NEW.role_generation_id AND a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation';
END;

CREATE TRIGGER state_revision_role_result_supersessions_insert AFTER INSERT ON role_result_supersessions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_result_supersessions_update AFTER UPDATE ON role_result_supersessions
WHEN OLD.role_result_id IS NOT NEW.role_result_id
  OR OLD.superseding_hook_event_id IS NOT NEW.superseding_hook_event_id
  OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.resume_invocation_id IS NOT NEW.resume_invocation_id
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.superseded_rejection_event_id IS NOT NEW.superseded_rejection_event_id
  OR OLD.audit_event_id IS NOT NEW.audit_event_id OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_role_result_supersessions_delete AFTER DELETE ON role_result_supersessions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_launch_permits_insert AFTER INSERT ON launch_permits
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_launch_permits_update AFTER UPDATE ON launch_permits
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.role IS NOT NEW.role
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.switch_intent_id IS NOT NEW.switch_intent_id OR OLD.state IS NOT NEW.state
  OR OLD.created_at IS NOT NEW.created_at OR OLD.consumed_at IS NOT NEW.consumed_at
  OR OLD.validation_dispatch IS NOT NEW.validation_dispatch OR OLD.lane_id IS NOT NEW.lane_id
  OR OLD.consumed_generation_id IS NOT NEW.consumed_generation_id
  OR OLD.setup_permit_id IS NOT NEW.setup_permit_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_launch_permits_delete AFTER DELETE ON launch_permits
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_sessions_insert AFTER INSERT ON sessions
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_sessions_delete AFTER DELETE ON sessions
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER sessions_schedule_binding_insert BEFORE INSERT ON sessions
WHEN (NEW.schedule_occurrence_id IS NULL)!=(NEW.schedule_authorization_id IS NULL)
 OR (NEW.schedule_occurrence_id IS NOT NULL AND NOT EXISTS(
     SELECT 1 FROM recipe_schedule_fires f
     JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
     JOIN role_generations g ON g.id=NEW.role_generation_id
     JOIN attempts member ON member.id=g.attempt_id AND member.task_id=f.task_id
     JOIN tasks t ON t.id=member.task_id AND t.project_id=a.project_id
     WHERE f.id=NEW.schedule_occurrence_id AND f.authorization_id=NEW.schedule_authorization_id
       AND f.allowance_reserved=1 AND f.invocations_spent>0
       AND (member.id=f.attempt_id OR (json_extract(a.scope_json,'$.schema')=2
         AND json_extract(a.scope_json,'$.preset')='build_and_review'
         AND member.parent_attempt_id=f.attempt_id AND EXISTS(
           SELECT 1 FROM single_agent_repair_receipts receipt
           JOIN single_agent_review_budgets budget ON budget.root_attempt_id=receipt.root_attempt_id
             AND budget.task_id=f.task_id AND budget.repair_attempt_id=receipt.child_attempt_id
           JOIN rework_intents intent ON intent.id=receipt.rework_intent_id
             AND intent.parent_attempt_id=f.attempt_id AND intent.new_attempt_id=member.id
             AND intent.snapshot_id=receipt.snapshot_id
           JOIN workflow_run_bindings binding ON binding.attempt_id=member.id
             AND binding.parent_attempt_id=f.attempt_id AND binding.source_snapshot_id=receipt.snapshot_id
           JOIN single_agent_review_deliveries delivery ON delivery.id=receipt.delivery_id
             AND delivery.root_attempt_id=f.attempt_id AND delivery.attempt_id=f.attempt_id
             AND delivery.task_id=f.task_id AND delivery.state='finished'
             AND delivery.result_binding_id=receipt.result_binding_id
             AND delivery.snapshot_id=receipt.snapshot_id AND delivery.candidate_hash=receipt.candidate_hash
           WHERE receipt.root_attempt_id=f.attempt_id AND receipt.child_attempt_id=member.id)))))
BEGIN SELECT RAISE(ABORT,'session schedule binding does not match its occurrence attempt'); END;

CREATE TRIGGER sessions_schedule_binding_update BEFORE UPDATE OF schedule_occurrence_id,schedule_authorization_id,role_generation_id ON sessions
WHEN (NEW.schedule_occurrence_id IS NULL)!=(NEW.schedule_authorization_id IS NULL)
 OR (OLD.schedule_occurrence_id IS NOT NULL AND (OLD.schedule_occurrence_id,OLD.schedule_authorization_id)
     IS NOT (NEW.schedule_occurrence_id,NEW.schedule_authorization_id))
 OR (NEW.schedule_occurrence_id IS NOT NULL AND NOT EXISTS(
     SELECT 1 FROM recipe_schedule_fires f
     JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
     JOIN role_generations g ON g.id=NEW.role_generation_id
     JOIN attempts member ON member.id=g.attempt_id AND member.task_id=f.task_id
     JOIN tasks t ON t.id=member.task_id AND t.project_id=a.project_id
     WHERE f.id=NEW.schedule_occurrence_id AND f.authorization_id=NEW.schedule_authorization_id
       AND f.allowance_reserved=1 AND f.invocations_spent>0
       AND (member.id=f.attempt_id OR (json_extract(a.scope_json,'$.schema')=2
         AND json_extract(a.scope_json,'$.preset')='build_and_review'
         AND member.parent_attempt_id=f.attempt_id AND EXISTS(
           SELECT 1 FROM single_agent_repair_receipts receipt
           JOIN single_agent_review_budgets budget ON budget.root_attempt_id=receipt.root_attempt_id
             AND budget.task_id=f.task_id AND budget.repair_attempt_id=receipt.child_attempt_id
           JOIN rework_intents intent ON intent.id=receipt.rework_intent_id
             AND intent.parent_attempt_id=f.attempt_id AND intent.new_attempt_id=member.id
             AND intent.snapshot_id=receipt.snapshot_id
           JOIN workflow_run_bindings binding ON binding.attempt_id=member.id
             AND binding.parent_attempt_id=f.attempt_id AND binding.source_snapshot_id=receipt.snapshot_id
           JOIN single_agent_review_deliveries delivery ON delivery.id=receipt.delivery_id
             AND delivery.root_attempt_id=f.attempt_id AND delivery.attempt_id=f.attempt_id
             AND delivery.task_id=f.task_id AND delivery.state='finished'
             AND delivery.result_binding_id=receipt.result_binding_id
             AND delivery.snapshot_id=receipt.snapshot_id AND delivery.candidate_hash=receipt.candidate_hash
           WHERE receipt.root_attempt_id=f.attempt_id AND receipt.child_attempt_id=member.id)))))
BEGIN SELECT RAISE(ABORT,'session schedule binding does not match its occurrence attempt'); END;

CREATE TRIGGER state_revision_sessions_update AFTER UPDATE ON sessions
WHEN OLD.id IS NOT NEW.id OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.provider IS NOT NEW.provider OR OLD.validation_cell IS NOT NEW.validation_cell
  OR OLD.status IS NOT NEW.status OR OLD.launch_config_json IS NOT NEW.launch_config_json
  OR OLD.executable_version IS NOT NEW.executable_version
  OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.native_identity_source IS NOT NEW.native_identity_source
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.capture_state IS NOT NEW.capture_state OR OLD.capture_error IS NOT NEW.capture_error
  OR OLD.hook_trust_state IS NOT NEW.hook_trust_state OR OLD.exit_json IS NOT NEW.exit_json
  OR OLD.created_at IS NOT NEW.created_at
  OR OLD.native_identity_verified_at IS NOT NEW.native_identity_verified_at
  OR OLD.readiness_state IS NOT NEW.readiness_state
  OR OLD.invocation_input_json IS NOT NEW.invocation_input_json
  OR OLD.workflow_version IS NOT NEW.workflow_version OR OLD.workflow_hash IS NOT NEW.workflow_hash
  OR OLD.prompt_hash IS NOT NEW.prompt_hash OR OLD.launch_state IS NOT NEW.launch_state
  OR OLD.launch_error IS NOT NEW.launch_error OR OLD.resume_count IS NOT NEW.resume_count
  OR OLD.capability_key IS NOT NEW.capability_key OR OLD.capability_identity_json IS NOT NEW.capability_identity_json
  OR OLD.recovery_root_pid IS NOT NEW.recovery_root_pid OR OLD.recovery_process_group_id IS NOT NEW.recovery_process_group_id
  OR OLD.desired_running IS NOT NEW.desired_running OR OLD.launch_boot_identity IS NOT NEW.launch_boot_identity
  OR OLD.recovery_anchor_json IS NOT NEW.recovery_anchor_json
  OR OLD.initial_hook_event_boundary_rowid IS NOT NEW.initial_hook_event_boundary_rowid
  OR OLD.lane_id IS NOT NEW.lane_id OR OLD.setup_permit_id IS NOT NEW.setup_permit_id
  OR OLD.interrupt_requested_at IS NOT NEW.interrupt_requested_at
  OR OLD.provider_validation_invocation_id IS NOT NEW.provider_validation_invocation_id
  OR OLD.first_use_id IS NOT NEW.first_use_id
  OR OLD.schedule_occurrence_id IS NOT NEW.schedule_occurrence_id
  OR OLD.schedule_authorization_id IS NOT NEW.schedule_authorization_id
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_hook_events_insert AFTER INSERT ON hook_events
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_hook_events_update AFTER UPDATE ON hook_events
WHEN OLD.id IS NOT NEW.id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.provider IS NOT NEW.provider
  OR OLD.event_name IS NOT NEW.event_name OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.payload_json IS NOT NEW.payload_json OR OLD.peer_pid IS NOT NEW.peer_pid
  OR OLD.peer_process_group_id IS NOT NEW.peer_process_group_id
  OR OLD.peer_start_marker IS NOT NEW.peer_start_marker
  OR OLD.provenance_state IS NOT NEW.provenance_state OR OLD.received_at IS NOT NEW.received_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_hook_events_delete AFTER DELETE ON hook_events
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_session_processes_insert AFTER INSERT ON session_processes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_session_processes_update AFTER UPDATE ON session_processes
WHEN OLD.session_id IS NOT NEW.session_id OR OLD.pid IS NOT NEW.pid
  OR OLD.native_start_marker IS NOT NEW.native_start_marker
  OR OLD.process_group_id IS NOT NEW.process_group_id OR OLD.parent_pid IS NOT NEW.parent_pid
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_session_processes_delete AFTER DELETE ON session_processes
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_resume_invocations_insert AFTER INSERT ON resume_invocations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_resume_invocations_delete AFTER DELETE ON resume_invocations
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER resume_schedule_binding_insert BEFORE INSERT ON resume_invocations
WHEN NOT EXISTS(SELECT 1 FROM sessions s WHERE s.id=NEW.session_id
    AND s.schedule_occurrence_id IS NEW.schedule_occurrence_id
    AND s.schedule_authorization_id IS NEW.schedule_authorization_id
    AND (NEW.schedule_occurrence_id IS NULL
      OR NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations a
        WHERE a.id=NEW.schedule_authorization_id AND json_extract(a.scope_json,'$.schema')=2)
      OR EXISTS(SELECT 1 FROM role_generations g
        JOIN execution_bindings e ON e.role_generation_id=g.id
        WHERE g.id=s.role_generation_id AND g.role='single_agent' AND e.session_contract='retained')))
BEGIN SELECT RAISE(ABORT,'resume schedule binding must match its session'); END;

CREATE TRIGGER resume_schedule_binding_update BEFORE UPDATE OF schedule_occurrence_id,schedule_authorization_id,session_id ON resume_invocations
WHEN (OLD.schedule_occurrence_id IS NOT NULL AND (OLD.schedule_occurrence_id,OLD.schedule_authorization_id)
     IS NOT (NEW.schedule_occurrence_id,NEW.schedule_authorization_id))
 OR NOT EXISTS(SELECT 1 FROM sessions s WHERE s.id=NEW.session_id
    AND s.schedule_occurrence_id IS NEW.schedule_occurrence_id
    AND s.schedule_authorization_id IS NEW.schedule_authorization_id
    AND (NEW.schedule_occurrence_id IS NULL
      OR NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations a
        WHERE a.id=NEW.schedule_authorization_id AND json_extract(a.scope_json,'$.schema')=2)
      OR EXISTS(SELECT 1 FROM role_generations g
        JOIN execution_bindings e ON e.role_generation_id=g.id
        WHERE g.id=s.role_generation_id AND g.role='single_agent' AND e.session_contract='retained')))
BEGIN SELECT RAISE(ABORT,'resume schedule binding must match its session'); END;

CREATE TRIGGER state_revision_resume_invocations_update AFTER UPDATE ON resume_invocations
WHEN OLD.id IS NOT NEW.id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.resume_ordinal IS NOT NEW.resume_ordinal
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.launch_config_json IS NOT NEW.launch_config_json
  OR OLD.capability_key IS NOT NEW.capability_key
  OR OLD.capability_identity_json IS NOT NEW.capability_identity_json
  OR OLD.state IS NOT NEW.state OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.error IS NOT NEW.error OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at OR OLD.prior_exit_json IS NOT NEW.prior_exit_json
  OR OLD.prior_transcript_epoch IS NOT NEW.prior_transcript_epoch
  OR OLD.prior_launch_boot_identity IS NOT NEW.prior_launch_boot_identity
  OR OLD.prior_recovery_anchor_json IS NOT NEW.prior_recovery_anchor_json
  OR OLD.prior_recovery_root_pid IS NOT NEW.prior_recovery_root_pid
  OR OLD.prior_recovery_process_group_id IS NOT NEW.prior_recovery_process_group_id
  OR OLD.hook_event_boundary_rowid IS NOT NEW.hook_event_boundary_rowid
  OR OLD.schedule_occurrence_id IS NOT NEW.schedule_occurrence_id
  OR OLD.schedule_authorization_id IS NOT NEW.schedule_authorization_id
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_input_leases_insert AFTER INSERT ON input_leases
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_input_leases_update AFTER UPDATE ON input_leases
WHEN OLD.session_id IS NOT NEW.session_id OR OLD.lease_id_hash IS NOT NEW.lease_id_hash
  OR OLD.owner_kind IS NOT NEW.owner_kind OR OLD.owner_id IS NOT NEW.owner_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.revoked_at IS NOT NEW.revoked_at OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_input_leases_delete AFTER DELETE ON input_leases
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_guidance_messages_insert AFTER INSERT ON guidance_messages
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_guidance_messages_delete AFTER DELETE ON guidance_messages
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER guidance_submitted_form_paired BEFORE INSERT ON guidance_messages
WHEN (NEW.submitted_text IS NULL) != (NEW.submitted_digest IS NULL)
BEGIN
    SELECT RAISE(ABORT, 'guidance submitted text and digest are recorded together');
END;

CREATE TRIGGER guidance_submitted_form_once
BEFORE UPDATE OF submitted_text, submitted_digest ON guidance_messages
WHEN (NEW.submitted_text IS NULL) != (NEW.submitted_digest IS NULL)
  OR (OLD.submitted_text IS NOT NULL
      AND (NEW.submitted_text IS NOT OLD.submitted_text
        OR NEW.submitted_digest IS NOT OLD.submitted_digest))
BEGIN
    SELECT RAISE(ABORT, 'guidance submitted form is recorded once with its digest');
END;

CREATE TRIGGER state_revision_guidance_messages_update AFTER UPDATE ON guidance_messages
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.body IS NOT NEW.body
  OR OLD.state IS NOT NEW.state OR OLD.reason IS NOT NEW.reason
  OR OLD.created_at IS NOT NEW.created_at OR OLD.acknowledged_at IS NOT NEW.acknowledged_at
  OR OLD.written_at IS NOT NEW.written_at OR OLD.submitted_at IS NOT NEW.submitted_at
  OR OLD.delivery_session_id IS NOT NEW.delivery_session_id
  OR OLD.delivery_transcript_epoch IS NOT NEW.delivery_transcript_epoch
  OR OLD.delivery_resume_invocation_id IS NOT NEW.delivery_resume_invocation_id
  OR OLD.message_revision IS NOT NEW.message_revision
  OR (OLD.submitted_text IS NULL AND OLD.submitted_digest IS NULL)
     IS NOT (NEW.submitted_text IS NULL AND NEW.submitted_digest IS NULL)
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER state_revision_switch_intents_insert AFTER INSERT ON switch_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_switch_intents_update AFTER UPDATE ON switch_intents
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.role IS NOT NEW.role
  OR OLD.old_generation_id IS NOT NEW.old_generation_id
  OR OLD.requested_settings_revision IS NOT NEW.requested_settings_revision
  OR OLD.checkpoint_snapshot_id IS NOT NEW.checkpoint_snapshot_id
  OR OLD.handoff_json IS NOT NEW.handoff_json OR OLD.state IS NOT NEW.state
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.expected_task_version IS NOT NEW.expected_task_version
  OR OLD.config_json IS NOT NEW.config_json OR OLD.authority_fence IS NOT NEW.authority_fence
  OR OLD.profile_binding_hash IS NOT NEW.profile_binding_hash
  OR OLD.new_generation_id IS NOT NEW.new_generation_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_switch_intents_delete AFTER DELETE ON switch_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_cmux_session_surfaces_insert AFTER INSERT ON cmux_session_surfaces
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_cmux_session_surfaces_update AFTER UPDATE ON cmux_session_surfaces
WHEN OLD.id IS NOT NEW.id OR OLD.task_workspace_id IS NOT NEW.task_workspace_id
  OR OLD.service_boot_id IS NOT NEW.service_boot_id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.binding_revision IS NOT NEW.binding_revision
  OR OLD.workspace_id IS NOT NEW.workspace_id OR OLD.surface_id IS NOT NEW.surface_id
  OR OLD.surface_state IS NOT NEW.surface_state
  OR OLD.attachment_state IS NOT NEW.attachment_state
  OR OLD.desired_input_state IS NOT NEW.desired_input_state
  OR OLD.actual_input_state IS NOT NEW.actual_input_state
  OR OLD.control_revision IS NOT NEW.control_revision
  OR OLD.applied_revision IS NOT NEW.applied_revision OR OLD.last_error IS NOT NEW.last_error
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_cmux_session_surfaces_delete AFTER DELETE ON cmux_session_surfaces
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_task_access_grants_insert AFTER INSERT ON task_access_grants
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER state_revision_task_access_grants_update AFTER UPDATE ON task_access_grants
WHEN OLD.id IS NOT NEW.id
  OR OLD.task_id IS NOT NEW.task_id
  OR OLD.ready_version IS NOT NEW.ready_version
  OR OLD.reserved_attempt IS NOT NEW.reserved_attempt
  OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.folder IS NOT NEW.folder
  OR OLD.scope_hash IS NOT NEW.scope_hash
  OR OLD.state IS NOT NEW.state
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER state_revision_task_access_grants_delete AFTER DELETE ON task_access_grants
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER state_revision_permission_requests_insert AFTER INSERT ON permission_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_requests_update AFTER UPDATE ON permission_requests
WHEN OLD.id IS NOT NEW.id OR OLD.hook_invocation_nonce IS NOT NEW.hook_invocation_nonce
  OR OLD.connection_nonce IS NOT NEW.connection_nonce OR OLD.provider IS NOT NEW.provider
  OR OLD.project_id IS NOT NEW.project_id OR OLD.task_id IS NOT NEW.task_id
  OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.role IS NOT NEW.role
  OR OLD.service_boot_id IS NOT NEW.service_boot_id
  OR OLD.native_session_id IS NOT NEW.native_session_id OR OLD.cwd IS NOT NEW.cwd
  OR OLD.policy_fingerprint IS NOT NEW.policy_fingerprint OR OLD.tool_name IS NOT NEW.tool_name
  OR OLD.input_digest IS NOT NEW.input_digest OR OLD.input_json IS NOT NEW.input_json
  OR OLD.requested_access_json IS NOT NEW.requested_access_json OR OLD.reason IS NOT NEW.reason
  OR OLD.command_display IS NOT NEW.command_display OR OLD.family_json IS NOT NEW.family_json
  OR OLD.family_unavailable_reason IS NOT NEW.family_unavailable_reason
  OR OLD.created_at IS NOT NEW.created_at OR OLD.deadline_at IS NOT NEW.deadline_at
  OR OLD.state IS NOT NEW.state OR OLD.revision IS NOT NEW.revision
  OR OLD.decision_kind IS NOT NEW.decision_kind OR OLD.decision_actor IS NOT NEW.decision_actor
  OR OLD.decision_reason IS NOT NEW.decision_reason
  OR OLD.matching_rule_id IS NOT NEW.matching_rule_id OR OLD.decided_at IS NOT NEW.decided_at
  OR OLD.delivery_state IS NOT NEW.delivery_state
  OR OLD.delivery_reserved_at IS NOT NEW.delivery_reserved_at
  OR OLD.reserved_behavior IS NOT NEW.reserved_behavior
  OR OLD.delivered_at IS NOT NEW.delivered_at
  OR OLD.delivery_unknown_at IS NOT NEW.delivery_unknown_at
  OR OLD.delivery_reason IS NOT NEW.delivery_reason OR OLD.consumed_at IS NOT NEW.consumed_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_requests_delete AFTER DELETE ON permission_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_rules_insert AFTER INSERT ON permission_rules
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_rules_update AFTER UPDATE ON permission_rules
WHEN OLD.id IS NOT NEW.id OR OLD.provider IS NOT NEW.provider
  OR OLD.project_id IS NOT NEW.project_id OR OLD.role IS NOT NEW.role
  OR OLD.lifetime IS NOT NEW.lifetime OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.registered_root IS NOT NEW.registered_root
  OR OLD.repository_identity IS NOT NEW.repository_identity
  OR OLD.worktree_path IS NOT NEW.worktree_path
  OR OLD.executable_kind IS NOT NEW.executable_kind
  OR OLD.executable_value IS NOT NEW.executable_value
  OR OLD.display_family IS NOT NEW.display_family
  OR OLD.policy_fingerprint IS NOT NEW.policy_fingerprint
  OR OLD.created_by IS NOT NEW.created_by OR OLD.created_at IS NOT NEW.created_at
  OR OLD.revoked_at IS NOT NEW.revoked_at OR OLD.revoked_by IS NOT NEW.revoked_by
  OR OLD.revoke_reason IS NOT NEW.revoke_reason OR OLD.last_used_at IS NOT NEW.last_used_at
  OR OLD.use_count IS NOT NEW.use_count OR OLD.revision IS NOT NEW.revision
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_rules_delete AFTER DELETE ON permission_rules
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_request_hooks_insert AFTER INSERT ON permission_request_hooks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_request_hooks_update AFTER UPDATE ON permission_request_hooks
WHEN OLD.permission_request_id IS NOT NEW.permission_request_id
  OR OLD.hook_event_id IS NOT NEW.hook_event_id OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_request_hooks_delete AFTER DELETE ON permission_request_hooks
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_native_resolutions_insert AFTER INSERT ON permission_native_resolutions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_native_resolutions_update AFTER UPDATE ON permission_native_resolutions
WHEN OLD.permission_request_id IS NOT NEW.permission_request_id
  OR OLD.resolution_kind IS NOT NEW.resolution_kind
  OR OLD.request_hook_event_id IS NOT NEW.request_hook_event_id
  OR OLD.pre_tool_hook_event_id IS NOT NEW.pre_tool_hook_event_id
  OR OLD.resolving_hook_event_id IS NOT NEW.resolving_hook_event_id
  OR OLD.tool_use_id IS NOT NEW.tool_use_id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.native_session_id IS NOT NEW.native_session_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.resume_invocation_id IS NOT NEW.resume_invocation_id
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.observed_at IS NOT NEW.observed_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_permission_native_resolutions_delete AFTER DELETE ON permission_native_resolutions
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_budgets_insert AFTER INSERT ON review_budgets
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_budgets_update AFTER UPDATE ON review_budgets
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.review_kind IS NOT NEW.review_kind
  OR OLD.initial_allowance IS NOT NEW.initial_allowance
  OR OLD.extension_allowance IS NOT NEW.extension_allowance OR OLD.spent IS NOT NEW.spent
  OR OLD.version IS NOT NEW.version
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_budgets_delete AFTER DELETE ON review_budgets
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_requests_insert AFTER INSERT ON review_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_requests_update AFTER UPDATE ON review_requests
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.review_kind IS NOT NEW.review_kind OR OLD.candidate_hash IS NOT NEW.candidate_hash
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.prompt_hash IS NOT NEW.prompt_hash OR OLD.handoff_hash IS NOT NEW.handoff_hash
  OR OLD.delivery_state IS NOT NEW.delivery_state OR OLD.verdict IS NOT NEW.verdict
  OR OLD.feedback IS NOT NEW.feedback OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at OR OLD.session_id IS NOT NEW.session_id
  OR OLD.settings_revision IS NOT NEW.settings_revision
  OR OLD.budget_spent_at IS NOT NEW.budget_spent_at
  OR OLD.ambiguity_state IS NOT NEW.ambiguity_state OR OLD.resume_count IS NOT NEW.resume_count
  OR OLD.operation_key IS NOT NEW.operation_key OR OLD.prompt_text IS NOT NEW.prompt_text
  OR OLD.handoff_json IS NOT NEW.handoff_json OR OLD.review_scope_hash IS NOT NEW.review_scope_hash
  OR OLD.replacement_of IS NOT NEW.replacement_of OR OLD.replacement_operation IS NOT NEW.replacement_operation
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_review_requests_delete AFTER DELETE ON review_requests
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_rework_intents_insert AFTER INSERT ON rework_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_rework_intents_update AFTER UPDATE ON rework_intents
WHEN OLD.id IS NOT NEW.id OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.parent_attempt_id IS NOT NEW.parent_attempt_id
  OR OLD.new_attempt_id IS NOT NEW.new_attempt_id OR OLD.snapshot_id IS NOT NEW.snapshot_id
  OR OLD.feedback IS NOT NEW.feedback OR OLD.carry_plan_approval IS NOT NEW.carry_plan_approval
  OR OLD.scope_hash IS NOT NEW.scope_hash
  OR OLD.configuration_hash IS NOT NEW.configuration_hash OR OLD.state IS NOT NEW.state
  OR OLD.result_json IS NOT NEW.result_json OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_rework_intents_delete AFTER DELETE ON rework_intents
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_suites_insert AFTER INSERT ON check_suites
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_suites_update AFTER UPDATE ON check_suites
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id OR OLD.name IS NOT NEW.name
  OR OLD.position IS NOT NEW.position OR OLD.executable IS NOT NEW.executable
  OR OLD.arguments_json IS NOT NEW.arguments_json
  OR OLD.timeout_seconds IS NOT NEW.timeout_seconds OR OLD.enabled IS NOT NEW.enabled
  OR OLD.version IS NOT NEW.version OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_suites_delete AFTER DELETE ON check_suites
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_runs_insert AFTER INSERT ON check_runs
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_runs_update AFTER UPDATE ON check_runs
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.candidate_hash IS NOT NEW.candidate_hash OR OLD.executable IS NOT NEW.executable
  OR OLD.arguments_json IS NOT NEW.arguments_json OR OLD.cwd IS NOT NEW.cwd
  OR OLD.status IS NOT NEW.status OR OLD.exit_code IS NOT NEW.exit_code
  OR OLD.evidence_json IS NOT NEW.evidence_json OR OLD.created_at IS NOT NEW.created_at
  OR OLD.finished_at IS NOT NEW.finished_at OR OLD.suite_name IS NOT NEW.suite_name
  OR OLD.check_suite_version IS NOT NEW.check_suite_version
  OR OLD.launch_state IS NOT NEW.launch_state OR OLD.launch_error IS NOT NEW.launch_error
  OR OLD.recovery_root_pid IS NOT NEW.recovery_root_pid
  OR OLD.recovery_process_group_id IS NOT NEW.recovery_process_group_id
  OR OLD.launch_boot_identity IS NOT NEW.launch_boot_identity
  OR OLD.recovery_anchor_json IS NOT NEW.recovery_anchor_json
  OR OLD.check_id IS NOT NEW.check_id
  OR OLD.selected_check_revision IS NOT NEW.selected_check_revision
  OR OLD.inputs_hash IS NOT NEW.inputs_hash
  OR OLD.acceptance_coverage_json IS NOT NEW.acceptance_coverage_json
  OR OLD.elapsed_millis IS NOT NEW.elapsed_millis
  OR OLD.freshness_state IS NOT NEW.freshness_state
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_check_runs_delete AFTER DELETE ON check_runs
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER ledger_check AFTER INSERT ON check_runs BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,attempt_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'check',NEW.id,t.id,a.id,NEW.created_at
    FROM attempts a JOIN tasks t ON t.id=a.task_id
    WHERE a.id=NEW.attempt_id AND a.status!='capability_validation' AND a.setup_operation_id IS NULL AND t.lifecycle!='validation';
END;

CREATE TRIGGER state_revision_single_agent_review_budgets_insert AFTER INSERT ON single_agent_review_budgets BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_budgets_delete AFTER DELETE ON single_agent_review_budgets BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_budgets_update AFTER UPDATE ON single_agent_review_budgets
WHEN (OLD.task_id, OLD.root_attempt_id, OLD.repair_attempt_id, OLD.created_at) IS NOT (NEW.task_id,
      NEW.root_attempt_id, NEW.repair_attempt_id, NEW.created_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_deliveries_insert AFTER INSERT ON single_agent_review_deliveries BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_deliveries_delete AFTER DELETE ON single_agent_review_deliveries BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_deliveries_update AFTER UPDATE ON single_agent_review_deliveries
WHEN (OLD.id, OLD.task_id, OLD.root_attempt_id, OLD.attempt_id, OLD.ordinal, OLD.result_binding_id,
      OLD.snapshot_id, OLD.candidate_hash, OLD.definition_hash, OLD.profile_binding_hash,
      OLD.reviewer_profile_revision_id, OLD.reviewer_profile_hash, OLD.selected_check_revision,
      OLD.check_receipts_json, OLD.materialization_path, OLD.materialization_identity,
      OLD.role_generation_id, OLD.session_id, OLD.credential_id, OLD.transcript_epoch, OLD.state,
      OLD.reason, OLD.created_at, OLD.updated_at)
IS NOT (NEW.id, NEW.task_id, NEW.root_attempt_id, NEW.attempt_id, NEW.ordinal, NEW.result_binding_id,
      NEW.snapshot_id, NEW.candidate_hash, NEW.definition_hash, NEW.profile_binding_hash,
      NEW.reviewer_profile_revision_id, NEW.reviewer_profile_hash, NEW.selected_check_revision,
      NEW.check_receipts_json, NEW.materialization_path, NEW.materialization_identity,
      NEW.role_generation_id, NEW.session_id, NEW.credential_id, NEW.transcript_epoch, NEW.state,
      NEW.reason, NEW.created_at, NEW.updated_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_results_insert AFTER INSERT ON single_agent_review_results BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_results_update AFTER UPDATE ON single_agent_review_results
WHEN (OLD.delivery_id, OLD.role_result_id, OLD.operation_id, OLD.request_hash, OLD.verdict, OLD.summary,
      OLD.findings_json, OLD.created_at)
IS NOT (NEW.delivery_id, NEW.role_result_id, NEW.operation_id, NEW.request_hash, NEW.verdict, NEW.summary,
      NEW.findings_json, NEW.created_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_review_results_delete AFTER DELETE ON single_agent_review_results BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER single_agent_review_results_immutable BEFORE UPDATE ON single_agent_review_results BEGIN SELECT RAISE(ABORT,'review verdicts are immutable'); END;

CREATE TRIGGER state_revision_single_agent_repair_receipts_insert AFTER INSERT ON single_agent_repair_receipts BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_repair_receipts_update AFTER UPDATE ON single_agent_repair_receipts
WHEN (OLD.root_attempt_id, OLD.delivery_id, OLD.result_binding_id, OLD.snapshot_id, OLD.candidate_hash,
      OLD.child_attempt_id, OLD.rework_intent_id, OLD.created_at)
IS NOT (NEW.root_attempt_id, NEW.delivery_id, NEW.result_binding_id, NEW.snapshot_id, NEW.candidate_hash,
      NEW.child_attempt_id, NEW.rework_intent_id, NEW.created_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_repair_receipts_delete AFTER DELETE ON single_agent_repair_receipts BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER single_agent_repair_receipts_immutable BEFORE UPDATE ON single_agent_repair_receipts BEGIN SELECT RAISE(ABORT,'review repair receipts are immutable'); END;

CREATE TRIGGER single_agent_repair_receipts_immutable_delete
BEFORE DELETE ON single_agent_repair_receipts
BEGIN SELECT RAISE(ABORT,'review repair receipt history is immutable'); END;

CREATE TRIGGER state_revision_single_agent_admission_challenges_insert AFTER INSERT ON single_agent_admission_challenges BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_admission_challenges_delete AFTER DELETE ON single_agent_admission_challenges BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_single_agent_admission_challenges_update AFTER UPDATE ON single_agent_admission_challenges
WHEN (OLD.task_id, OLD.admission_id, OLD.purpose, OLD.nonce, OLD.answer_hash, OLD.first_session_id,
      OLD.first_native_session_id, OLD.first_result_id, OLD.final_result_id, OLD.state, OLD.created_at,
      OLD.updated_at)
IS NOT (NEW.task_id, NEW.admission_id, NEW.purpose, NEW.nonce, NEW.answer_hash, NEW.first_session_id,
      NEW.first_native_session_id, NEW.first_result_id, NEW.final_result_id, NEW.state, NEW.created_at,
      NEW.updated_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipes_insert AFTER INSERT ON task_recipes
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipes_update AFTER UPDATE ON task_recipes
WHEN OLD.id IS NOT NEW.id
  OR OLD.project_id IS NOT NEW.project_id
  OR OLD.name IS NOT NEW.name
  OR OLD.current_revision IS NOT NEW.current_revision
  OR OLD.version IS NOT NEW.version
  OR OLD.archived_at IS NOT NEW.archived_at
  OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipes_delete AFTER DELETE ON task_recipes
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipe_revisions_insert AFTER INSERT ON task_recipe_revisions BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipe_revisions_delete AFTER DELETE ON task_recipe_revisions BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipe_revisions_update AFTER UPDATE ON task_recipe_revisions
WHEN (OLD.id, OLD.recipe_id, OLD.revision, OLD.title, OLD.description, OLD.acceptance_criteria_json,
      OLD.priority, OLD.profile_revision_id, OLD.required_check_ids_json, OLD.config_revision_id,
      OLD.configuration_hash, OLD.workflow_version, OLD.workflow_hash, OLD.created_at, OLD.family,
      OLD.preset, OLD.definition_id, OLD.execution_config_revision_id, OLD.primary_profile_revision_id,
      OLD.primary_profile_hash, OLD.reviewer_profile_revision_id, OLD.reviewer_profile_hash)
IS NOT (NEW.id, NEW.recipe_id, NEW.revision, NEW.title, NEW.description, NEW.acceptance_criteria_json,
      NEW.priority, NEW.profile_revision_id, NEW.required_check_ids_json, NEW.config_revision_id,
      NEW.configuration_hash, NEW.workflow_version, NEW.workflow_hash, NEW.created_at, NEW.family,
      NEW.preset, NEW.definition_id, NEW.execution_config_revision_id, NEW.primary_profile_revision_id,
      NEW.primary_profile_hash, NEW.reviewer_profile_revision_id, NEW.reviewer_profile_hash)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER task_recipe_revisions_immutable BEFORE UPDATE ON task_recipe_revisions BEGIN SELECT RAISE(ABORT,'recipe revisions are immutable'); END;

CREATE TRIGGER state_revision_task_recipe_bindings_insert AFTER INSERT ON task_recipe_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipe_bindings_delete AFTER DELETE ON task_recipe_bindings BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_task_recipe_bindings_update AFTER UPDATE ON task_recipe_bindings
WHEN (OLD.task_id, OLD.project_id, OLD.recipe_revision_id, OLD.profile_revision_id,
      OLD.required_check_ids_json, OLD.config_revision_id, OLD.configuration_hash, OLD.workflow_version,
      OLD.workflow_hash, OLD.schedule_id, OLD.scheduled_for_utc, OLD.created_at, OLD.family, OLD.preset,
      OLD.definition_id, OLD.execution_config_revision_id, OLD.primary_profile_revision_id,
      OLD.primary_profile_hash, OLD.reviewer_profile_revision_id, OLD.reviewer_profile_hash)
IS NOT (NEW.task_id, NEW.project_id, NEW.recipe_revision_id, NEW.profile_revision_id,
      NEW.required_check_ids_json, NEW.config_revision_id, NEW.configuration_hash, NEW.workflow_version,
      NEW.workflow_hash, NEW.schedule_id, NEW.scheduled_for_utc, NEW.created_at, NEW.family, NEW.preset,
      NEW.definition_id, NEW.execution_config_revision_id, NEW.primary_profile_revision_id,
      NEW.primary_profile_hash, NEW.reviewer_profile_revision_id, NEW.reviewer_profile_hash)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER task_recipe_bindings_immutable BEFORE UPDATE ON task_recipe_bindings BEGIN SELECT RAISE(ABORT,'recipe provenance is immutable'); END;

CREATE TRIGGER schedule_authorization_scope_insert BEFORE INSERT ON recipe_schedule_authorizations
WHEN NOT EXISTS(SELECT 1 FROM task_recipe_revisions rr JOIN task_recipes r ON r.id=rr.recipe_id
    WHERE rr.id=NEW.recipe_revision_id AND r.project_id=NEW.project_id
      AND rr.family='single_agent'
      AND ((rr.preset='repository_research' AND json_extract(NEW.scope_json,'$.schema')=1)
        OR (rr.preset IN ('single_agent','build_and_review')
          AND json_extract(NEW.scope_json,'$.schema')=2
          AND json_extract(NEW.scope_json,'$.preset')=rr.preset)))
BEGIN SELECT RAISE(ABORT,'schedule authorization scope must match its recipe family and preset'); END;

CREATE TRIGGER schedule_authorization_immutable_update BEFORE UPDATE ON recipe_schedule_authorizations
WHEN (OLD.id,OLD.project_id,OLD.schedule_id,OLD.recipe_revision_id,OLD.scope_json,OLD.scope_hash,
      OLD.max_occurrences,OLD.max_invocations_per_occurrence,OLD.max_runtime_seconds,
      OLD.start_window_seconds,OLD.created_by,OLD.created_at)
 IS NOT (NEW.id,NEW.project_id,NEW.schedule_id,NEW.recipe_revision_id,NEW.scope_json,NEW.scope_hash,
      NEW.max_occurrences,NEW.max_invocations_per_occurrence,NEW.max_runtime_seconds,
      NEW.start_window_seconds,NEW.created_by,NEW.created_at)
 OR (OLD.revoked_at IS NOT NULL AND (OLD.revoked_at,OLD.revoked_by,OLD.revocation_reason)
     IS NOT (NEW.revoked_at,NEW.revoked_by,NEW.revocation_reason))
 OR (OLD.restore_invalidated_at IS NOT NULL AND OLD.restore_invalidated_at IS NOT NEW.restore_invalidated_at)
BEGIN SELECT RAISE(ABORT,'schedule authorization is immutable except first revocation or restore invalidation'); END;

CREATE TRIGGER schedule_authorization_immutable_delete BEFORE DELETE ON recipe_schedule_authorizations
BEGIN SELECT RAISE(ABORT,'schedule authorization history is immutable'); END;

CREATE TRIGGER state_revision_recipe_schedule_authorizations_insert AFTER INSERT ON recipe_schedule_authorizations
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedule_authorizations_update AFTER UPDATE ON recipe_schedule_authorizations
WHEN (OLD.revoked_at,OLD.revoked_by,OLD.revocation_reason,OLD.restore_invalidated_at)
 IS NOT (NEW.revoked_at,NEW.revoked_by,NEW.revocation_reason,NEW.restore_invalidated_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedule_authorizations_delete AFTER DELETE ON recipe_schedule_authorizations
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER schedule_authorization_revoke_permissions
AFTER UPDATE OF revoked_at ON recipe_schedule_authorizations
WHEN OLD.revoked_at IS NULL AND NEW.revoked_at IS NOT NULL
BEGIN
    INSERT INTO audit_events(id,operation_id,actor_kind,event_code,entity_kind,entity_id,detail_json,created_at)
    SELECT lower(hex(randomblob(16))),lower(hex(randomblob(16))),'service',
        CASE pr.delivery_state WHEN 'reserved' THEN 'permission.response.delivery_unknown'
            ELSE 'permission.response.deny_required' END,
        'permission_request',pr.id,
        json_object('delivery_state',CASE pr.delivery_state WHEN 'reserved' THEN 'unknown'
            ELSE 'deny_required' END,
            'reason','Scheduled authorization revoked: ' || NEW.revocation_reason,
            'local_transport_only',json('true')),
        strftime('%Y-%m-%dT%H:%M:%fZ','now')
    FROM permission_requests pr
    WHERE pr.delivery_state IN ('not_reserved','reserved')
      AND EXISTS(SELECT 1 FROM sessions s JOIN recipe_schedule_fires f
          ON f.id=s.schedule_occurrence_id AND f.authorization_id=s.schedule_authorization_id
          WHERE s.id=pr.session_id AND s.schedule_authorization_id=NEW.id
            AND s.role_generation_id=pr.role_generation_id AND f.task_id=pr.task_id)
      AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
          WHERE native.permission_request_id=pr.id);

    UPDATE permission_requests SET
        state=CASE WHEN state='pending' THEN 'expired' ELSE state END,
        decision_kind=CASE WHEN state='pending' THEN COALESCE(decision_kind,'expired') ELSE decision_kind END,
        decision_actor=CASE WHEN state='pending' THEN COALESCE(decision_actor,'service_policy') ELSE decision_actor END,
        decision_reason=CASE WHEN state='pending' THEN COALESCE(decision_reason,
            'Scheduled authorization revoked: ' || NEW.revocation_reason) ELSE decision_reason END,
        decided_at=CASE WHEN state='pending' THEN COALESCE(decided_at,
            strftime('%Y-%m-%dT%H:%M:%fZ','now')) ELSE decided_at END,
        delivery_state=CASE delivery_state WHEN 'reserved' THEN 'unknown' ELSE 'deny_required' END,
        delivery_unknown_at=CASE WHEN delivery_state='reserved'
            THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE delivery_unknown_at END,
        delivery_reason='Scheduled authorization revoked: ' || NEW.revocation_reason,
        revision=revision+1,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
    WHERE delivery_state IN ('not_reserved','reserved')
      AND EXISTS(SELECT 1 FROM sessions s JOIN recipe_schedule_fires f
          ON f.id=s.schedule_occurrence_id AND f.authorization_id=s.schedule_authorization_id
          WHERE s.id=permission_requests.session_id AND s.schedule_authorization_id=NEW.id
            AND s.role_generation_id=permission_requests.role_generation_id AND f.task_id=permission_requests.task_id)
      AND NOT EXISTS(SELECT 1 FROM permission_native_resolutions native
          WHERE native.permission_request_id=permission_requests.id);
END;

CREATE TRIGGER schedule_active_authorization_insert BEFORE INSERT ON recipe_schedules
WHEN (NEW.mode='create_draft' AND NEW.active_authorization_id IS NOT NULL)
 OR (NEW.mode IN ('run_authorized_research','run_authorized_recipe') AND NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations a
     WHERE a.id=NEW.active_authorization_id AND a.schedule_id=NEW.id AND a.project_id=NEW.project_id
       AND a.recipe_revision_id=NEW.recipe_revision_id
       AND EXISTS(SELECT 1 FROM task_recipe_revisions rr WHERE rr.id=a.recipe_revision_id
         AND rr.family='single_agent'
         AND ((NEW.mode='run_authorized_research' AND rr.preset='repository_research'
             AND json_extract(a.scope_json,'$.schema')=1)
           OR (NEW.mode='run_authorized_recipe' AND rr.preset IN ('single_agent','build_and_review')
             AND json_extract(a.scope_json,'$.schema')=2
             AND json_extract(a.scope_json,'$.preset')=rr.preset)))
       AND a.revoked_at IS NULL AND a.restore_invalidated_at IS NULL))
BEGIN SELECT RAISE(ABORT,'schedule mode requires its own active authorization'); END;

CREATE TRIGGER schedule_active_authorization_update BEFORE UPDATE OF mode,active_authorization_id,project_id,recipe_revision_id ON recipe_schedules
WHEN (NEW.mode='create_draft' AND NEW.active_authorization_id IS NOT NULL)
 OR (NEW.mode IN ('run_authorized_research','run_authorized_recipe') AND NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations a
     WHERE a.id=NEW.active_authorization_id AND a.schedule_id=NEW.id AND a.project_id=NEW.project_id
       AND a.recipe_revision_id=NEW.recipe_revision_id
       AND EXISTS(SELECT 1 FROM task_recipe_revisions rr WHERE rr.id=a.recipe_revision_id
         AND rr.family='single_agent'
         AND ((NEW.mode='run_authorized_research' AND rr.preset='repository_research'
             AND json_extract(a.scope_json,'$.schema')=1)
           OR (NEW.mode='run_authorized_recipe' AND rr.preset IN ('single_agent','build_and_review')
             AND json_extract(a.scope_json,'$.schema')=2
             AND json_extract(a.scope_json,'$.preset')=rr.preset)))
       AND a.revoked_at IS NULL AND a.restore_invalidated_at IS NULL))
BEGIN SELECT RAISE(ABORT,'schedule mode requires its own active authorization'); END;

CREATE TRIGGER state_revision_recipe_schedules_update AFTER UPDATE ON recipe_schedules
WHEN (OLD.id,OLD.project_id,OLD.name,OLD.recipe_revision_id,OLD.cadence,OLD.anchor_utc,OLD.next_fire_utc,
 OLD.paused,OLD.version,OLD.archived_at,OLD.created_at,OLD.updated_at,OLD.mode,OLD.active_authorization_id)
 IS NOT (NEW.id,NEW.project_id,NEW.name,NEW.recipe_revision_id,NEW.cadence,NEW.anchor_utc,NEW.next_fire_utc,
 NEW.paused,NEW.version,NEW.archived_at,NEW.created_at,NEW.updated_at,NEW.mode,NEW.active_authorization_id)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedules_insert AFTER INSERT ON recipe_schedules
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedules_delete AFTER DELETE ON recipe_schedules
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER schedule_occurrence_identity_update BEFORE UPDATE ON recipe_schedule_fires
WHEN (OLD.id,OLD.schedule_id,OLD.scheduled_for_utc,OLD.recipe_revision_id,OLD.authorization_id,OLD.created_at)
 IS NOT (NEW.id,NEW.schedule_id,NEW.scheduled_for_utc,NEW.recipe_revision_id,NEW.authorization_id,NEW.created_at)
 OR (OLD.task_id IS NOT NULL AND OLD.task_id IS NOT NEW.task_id)
 OR (OLD.attempt_id IS NOT NULL AND OLD.attempt_id IS NOT NEW.attempt_id)
 OR NEW.allowance_reserved<OLD.allowance_reserved OR NEW.invocations_spent<OLD.invocations_spent
 OR (OLD.authorization_id IS NOT NULL AND OLD.outcome IN ('held','missed','finished')
     AND (NEW.outcome NOT IN ('held','missed','finished')
          OR NEW.task_id IS NOT OLD.task_id OR NEW.attempt_id IS NOT OLD.attempt_id
          OR NEW.allowance_reserved!=OLD.allowance_reserved OR NEW.invocations_spent!=OLD.invocations_spent))
 OR (OLD.first_reserved_at IS NOT NULL AND (OLD.first_reserved_at,OLD.runtime_deadline_utc)
     IS NOT (NEW.first_reserved_at,NEW.runtime_deadline_utc))
 OR (OLD.stop_requested_at IS NOT NULL AND (OLD.stop_requested_at,OLD.stop_reason)
     IS NOT (NEW.stop_requested_at,NEW.stop_reason))
 OR (OLD.stop_session_id IS NOT NULL AND (OLD.stop_session_id,OLD.stop_resume_invocation_id,
     OLD.stop_transcript_epoch) IS NOT (NEW.stop_session_id,
     NEW.stop_resume_invocation_id,NEW.stop_transcript_epoch))
 OR (OLD.stop_process_identity_json IS NOT NULL AND OLD.stop_process_identity_json IS NOT NEW.stop_process_identity_json)
BEGIN SELECT RAISE(ABORT,'schedule occurrence identity and spent allowance cannot be rewritten'); END;

CREATE TRIGGER schedule_occurrence_history_delete BEFORE DELETE ON recipe_schedule_fires
WHEN OLD.authorization_id IS NOT NULL
BEGIN SELECT RAISE(ABORT,'authorized schedule occurrence history is immutable'); END;

CREATE TRIGGER schedule_occurrence_scope_insert BEFORE INSERT ON recipe_schedule_fires
WHEN NEW.authorization_id IS NOT NULL AND (
 NOT EXISTS(SELECT 1 FROM recipe_schedule_authorizations a WHERE a.id=NEW.authorization_id
     AND a.schedule_id=NEW.schedule_id AND a.recipe_revision_id=NEW.recipe_revision_id
     AND (NEW.task_id IS NULL OR EXISTS(SELECT 1 FROM tasks t JOIN task_recipe_bindings b ON b.task_id=t.id
         WHERE t.id=NEW.task_id AND t.project_id=a.project_id AND b.project_id=a.project_id
           AND b.schedule_id=NEW.schedule_id AND b.scheduled_for_utc=NEW.scheduled_for_utc
           AND b.recipe_revision_id=NEW.recipe_revision_id)))
 OR (NEW.attempt_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE id=NEW.attempt_id AND task_id=NEW.task_id))
 OR NEW.invocations_spent>(SELECT max_invocations_per_occurrence FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)
 OR (NEW.first_reserved_at IS NOT NULL AND
     (julianday(NEW.runtime_deadline_utc)-julianday(NEW.first_reserved_at))*86400>
     (SELECT max_runtime_seconds FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)+0.001)
 OR (NEW.allowance_reserved=1 AND (SELECT count(*) FROM recipe_schedule_fires
     WHERE authorization_id=NEW.authorization_id AND allowance_reserved=1)>=
     (SELECT max_occurrences FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)))
BEGIN SELECT RAISE(ABORT,'schedule occurrence scope or allowance is invalid'); END;

CREATE TRIGGER schedule_occurrence_scope_update BEFORE UPDATE ON recipe_schedule_fires
WHEN NEW.authorization_id IS NOT NULL AND (
 (NEW.task_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM tasks t JOIN recipe_schedule_authorizations a
     ON a.project_id=t.project_id JOIN task_recipe_bindings b ON b.task_id=t.id
     WHERE t.id=NEW.task_id AND a.id=NEW.authorization_id AND b.project_id=a.project_id
       AND b.schedule_id=NEW.schedule_id AND b.scheduled_for_utc=NEW.scheduled_for_utc
       AND b.recipe_revision_id=NEW.recipe_revision_id))
 OR (NEW.attempt_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM attempts WHERE id=NEW.attempt_id AND task_id=NEW.task_id))
 OR NEW.invocations_spent>(SELECT max_invocations_per_occurrence FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)
 OR (NEW.first_reserved_at IS NOT NULL AND
     (julianday(NEW.runtime_deadline_utc)-julianday(NEW.first_reserved_at))*86400>
     (SELECT max_runtime_seconds FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)+0.001)
 OR (NEW.allowance_reserved>OLD.allowance_reserved AND (SELECT count(*) FROM recipe_schedule_fires
     WHERE authorization_id=NEW.authorization_id AND allowance_reserved=1)>=
     (SELECT max_occurrences FROM recipe_schedule_authorizations WHERE id=NEW.authorization_id)))
BEGIN SELECT RAISE(ABORT,'schedule occurrence scope or allowance is invalid'); END;

CREATE TRIGGER schedule_stop_binding_insert BEFORE INSERT ON recipe_schedule_fires
WHEN NEW.stop_session_id IS NOT NULL AND (
 NOT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
     WHERE s.id=NEW.stop_session_id AND g.attempt_id=NEW.attempt_id
       AND s.schedule_occurrence_id=NEW.id AND s.schedule_authorization_id=NEW.authorization_id
       AND (NEW.stop_resume_invocation_id IS NOT NULL OR s.transcript_epoch=NEW.stop_transcript_epoch))
 OR (NEW.stop_resume_invocation_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM resume_invocations r
     WHERE r.id=NEW.stop_resume_invocation_id AND r.session_id=NEW.stop_session_id
       AND r.transcript_epoch=NEW.stop_transcript_epoch AND r.schedule_occurrence_id=NEW.id)))
BEGIN SELECT RAISE(ABORT,'schedule stop target does not match its occurrence'); END;

CREATE TRIGGER schedule_stop_binding_update BEFORE UPDATE OF stop_session_id,stop_resume_invocation_id,stop_transcript_epoch ON recipe_schedule_fires
WHEN NEW.stop_session_id IS NOT NULL AND (
 NOT EXISTS(SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
     WHERE s.id=NEW.stop_session_id AND g.attempt_id=NEW.attempt_id
       AND s.schedule_occurrence_id=NEW.id AND s.schedule_authorization_id=NEW.authorization_id
       AND (NEW.stop_resume_invocation_id IS NOT NULL OR s.transcript_epoch=NEW.stop_transcript_epoch))
 OR (NEW.stop_resume_invocation_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM resume_invocations r
     WHERE r.id=NEW.stop_resume_invocation_id AND r.session_id=NEW.stop_session_id
       AND r.transcript_epoch=NEW.stop_transcript_epoch AND r.schedule_occurrence_id=NEW.id)))
BEGIN SELECT RAISE(ABORT,'schedule stop target does not match its occurrence'); END;

CREATE TRIGGER state_revision_recipe_schedule_fires_insert AFTER INSERT ON recipe_schedule_fires
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedule_fires_update AFTER UPDATE ON recipe_schedule_fires
WHEN (OLD.schedule_id,OLD.scheduled_for_utc,OLD.recipe_revision_id,OLD.outcome,OLD.task_id,OLD.reason,
 OLD.missed_first_utc,OLD.missed_last_utc,OLD.missed_count,OLD.created_at,OLD.id,OLD.authorization_id,
 OLD.attempt_id,OLD.allowance_reserved,OLD.invocations_spent,OLD.first_reserved_at,OLD.runtime_deadline_utc,
 OLD.last_observed_wall_utc,OLD.stop_requested_at,OLD.stop_reason,OLD.stop_session_id,
 OLD.stop_resume_invocation_id,OLD.stop_transcript_epoch,OLD.stop_process_identity_json)
 IS NOT (NEW.schedule_id,NEW.scheduled_for_utc,NEW.recipe_revision_id,NEW.outcome,NEW.task_id,NEW.reason,
 NEW.missed_first_utc,NEW.missed_last_utc,NEW.missed_count,NEW.created_at,NEW.id,NEW.authorization_id,
 NEW.attempt_id,NEW.allowance_reserved,NEW.invocations_spent,NEW.first_reserved_at,NEW.runtime_deadline_utc,
 NEW.last_observed_wall_utc,NEW.stop_requested_at,NEW.stop_reason,NEW.stop_session_id,
 NEW.stop_resume_invocation_id,NEW.stop_transcript_epoch,NEW.stop_process_identity_json)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedule_fires_delete AFTER DELETE ON recipe_schedule_fires
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER schedule_stop_target_scope_insert BEFORE INSERT ON recipe_schedule_stop_targets
WHEN NOT EXISTS(SELECT 1 FROM recipe_schedule_fires f JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
    WHERE f.id=NEW.occurrence_id AND f.authorization_id=NEW.authorization_id
      AND EXISTS(SELECT 1 FROM attempts member JOIN tasks task ON task.id=member.task_id
        WHERE member.id=NEW.attempt_id AND member.task_id=f.task_id AND task.project_id=a.project_id)
      AND (f.attempt_id=NEW.attempt_id OR (json_extract(a.scope_json,'$.schema')=2
        AND json_extract(a.scope_json,'$.preset')='build_and_review' AND EXISTS(SELECT 1 FROM single_agent_repair_receipts receipt
         JOIN single_agent_review_budgets budget ON budget.root_attempt_id=receipt.root_attempt_id
           AND budget.task_id=f.task_id AND budget.repair_attempt_id=receipt.child_attempt_id
         JOIN attempts child ON child.id=receipt.child_attempt_id AND child.parent_attempt_id=receipt.root_attempt_id
         JOIN workflow_run_bindings cb ON cb.attempt_id=child.id AND cb.parent_attempt_id=receipt.root_attempt_id
           AND cb.source_snapshot_id=receipt.snapshot_id AND cb.scope_hash=child.scope_hash
         JOIN rework_intents intent ON intent.id=receipt.rework_intent_id
           AND intent.parent_attempt_id=receipt.root_attempt_id AND intent.new_attempt_id=child.id
           AND intent.snapshot_id=receipt.snapshot_id AND intent.scope_hash=cb.scope_hash
           AND intent.configuration_hash IS child.configuration_hash
         JOIN single_agent_review_deliveries d ON d.id=receipt.delivery_id
           AND d.root_attempt_id=receipt.root_attempt_id AND d.attempt_id=receipt.root_attempt_id
           AND d.task_id=budget.task_id AND d.ordinal=1 AND d.state='finished'
           AND d.result_binding_id=receipt.result_binding_id AND d.snapshot_id=receipt.snapshot_id
           AND d.candidate_hash=receipt.candidate_hash
           AND d.definition_hash=json_extract(a.scope_json,'$.recipe.workflow_hash')
           AND d.reviewer_profile_revision_id=json_extract(a.scope_json,'$.reviewer_admission.profile_revision_id')
           AND d.reviewer_profile_hash=json_extract(a.scope_json,'$.reviewer_admission.profile_hash')
         JOIN workflow_result_bindings result ON result.id=receipt.result_binding_id
           AND result.attempt_id=receipt.root_attempt_id AND result.snapshot_id=receipt.snapshot_id
           AND result.candidate_hash=receipt.candidate_hash AND result.profile_binding_hash=d.profile_binding_hash
           AND result.selected_check_revision=d.selected_check_revision AND result.state='changes_requested'
         JOIN snapshots snapshot ON snapshot.id=receipt.snapshot_id AND snapshot.attempt_id=receipt.root_attempt_id
           AND snapshot.complete=1
         JOIN single_agent_review_results rejection ON rejection.delivery_id=d.id AND rejection.verdict='changes_requested'
         JOIN role_results report ON report.id=rejection.role_result_id AND report.outcome='review_complete'
           AND report.operation_id=rejection.operation_id AND report.session_id=d.session_id
           AND report.role_generation_id=d.role_generation_id AND report.consumed_at IS NOT NULL
           AND report.summary=rejection.summary
           AND json_extract(report.metadata_json,'$.delivery_id')=d.id
           AND json_extract(report.metadata_json,'$.result_binding_id')=receipt.result_binding_id
           AND json_extract(report.metadata_json,'$.candidate_hash')=receipt.candidate_hash
           AND json_extract(report.metadata_json,'$.verdict')='changes_requested'
           AND json_extract(report.metadata_json,'$.selected_check_revision')=d.selected_check_revision
           AND json_extract(report.metadata_json,'$.findings')=rejection.findings_json
         JOIN sessions session ON session.id=d.session_id AND session.role_generation_id=d.role_generation_id
           AND session.transcript_epoch=d.transcript_epoch AND session.native_session_id IS NOT NULL
           AND session.status='exited' AND session.resume_count=0
           AND json_extract(session.exit_json,'$.process_group_quiescent')=1
         JOIN role_generations generation ON generation.id=d.role_generation_id
           AND generation.attempt_id=receipt.root_attempt_id AND generation.role='single_agent_reviewer'
           AND generation.status='exited'
         JOIN role_credentials credential ON credential.id=d.credential_id AND credential.role_generation_id=generation.id
           AND credential.revoked_at IS NOT NULL
         JOIN execution_bindings execution ON execution.role_generation_id=generation.id
           AND execution.actor='single_agent_reviewer' AND execution.slot_key=generation.role
           AND execution.session_contract='fresh'
           AND execution.policy_hash=json_extract(a.scope_json,'$.reviewer_admission.policy_hash')
         JOIN operation_receipts operation ON operation.operation_id=report.operation_id
           AND operation.actor_key=generation.id AND operation.operation_kind='role_report'
           AND operation.request_hash=rejection.request_hash
         WHERE receipt.root_attempt_id=f.attempt_id AND receipt.child_attempt_id=NEW.attempt_id
           AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.id!=session.id
             AND other.provider=session.provider AND other.native_session_id=session.native_session_id))))
      AND f.stop_requested_at IS NOT NULL
      AND a.restore_invalidated_at IS NULL)
 OR (NEW.target_kind IN ('session','resume') AND NOT EXISTS(
    SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
    WHERE s.id=NEW.session_id AND g.id=NEW.role_generation_id AND g.attempt_id=NEW.attempt_id
      AND s.schedule_occurrence_id=NEW.occurrence_id AND s.schedule_authorization_id=NEW.authorization_id
      AND ((NEW.target_kind='session' AND s.transcript_epoch=NEW.transcript_epoch
            AND s.resume_count=0 AND (NEW.process_identity_json IS NULL OR s.process_identity_json=NEW.process_identity_json))
        OR (NEW.target_kind='resume' AND EXISTS(SELECT 1 FROM resume_invocations r
            WHERE r.id=NEW.resume_invocation_id AND r.session_id=s.id
              AND r.transcript_epoch=NEW.transcript_epoch AND r.schedule_occurrence_id=NEW.occurrence_id
              AND r.schedule_authorization_id=NEW.authorization_id
              AND (NEW.process_identity_json IS NULL OR r.process_identity_json=NEW.process_identity_json))))))
 OR (NEW.target_kind='check' AND NOT EXISTS(SELECT 1 FROM check_runs c
    WHERE c.id=NEW.check_run_id AND c.attempt_id=NEW.attempt_id
      AND (NEW.process_identity_json IS NULL OR c.recovery_anchor_json=NEW.process_identity_json)))
BEGIN SELECT RAISE(ABORT,'schedule stop target does not match its exact occurrence invocation'); END;

CREATE TRIGGER schedule_stop_target_identity_update BEFORE UPDATE ON recipe_schedule_stop_targets
WHEN (OLD.id,OLD.occurrence_id,OLD.authorization_id,OLD.attempt_id,OLD.target_kind,OLD.session_id,
      OLD.role_generation_id,OLD.resume_invocation_id,OLD.transcript_epoch,OLD.check_run_id,
      OLD.created_at)
 IS NOT (NEW.id,NEW.occurrence_id,NEW.authorization_id,NEW.attempt_id,NEW.target_kind,NEW.session_id,
      NEW.role_generation_id,NEW.resume_invocation_id,NEW.transcript_epoch,NEW.check_run_id,
      NEW.created_at)
 OR (OLD.process_identity_json IS NOT NEW.process_identity_json AND (
      OLD.process_identity_json IS NOT NULL OR NEW.process_identity_json IS NULL
      OR OLD.restore_invalidated_at IS NOT NULL OR NEW.restore_invalidated_at IS NOT NULL
      OR OLD.status='quiescent'
      -- Publication must also advance the existing observation/revision seam.
      OR (OLD.status,OLD.observed_at) IS (NEW.status,NEW.observed_at)
      OR NOT EXISTS(SELECT 1 FROM recipe_schedule_fires f
          WHERE f.id=NEW.occurrence_id AND f.outcome IN ('stop_requested','recovery_required'))
      OR (NEW.target_kind IN ('session','resume') AND NOT EXISTS(
          SELECT 1 FROM sessions s WHERE s.id=NEW.session_id
            AND s.role_generation_id=NEW.role_generation_id AND s.transcript_epoch=NEW.transcript_epoch
            AND ((NEW.target_kind='session' AND s.resume_count=0 AND s.launch_state!='reserved')
              OR (NEW.target_kind='resume' AND EXISTS(SELECT 1 FROM resume_invocations r
                WHERE r.id=NEW.resume_invocation_id AND r.session_id=s.id
                  AND r.transcript_epoch=s.transcript_epoch AND r.state!='reserved')))))
      OR (NOT EXISTS(SELECT 1 FROM recipe_schedule_fires f JOIN recipe_schedule_authorizations a ON a.id=f.authorization_id
    WHERE f.id=NEW.occurrence_id AND f.authorization_id=NEW.authorization_id
      AND EXISTS(SELECT 1 FROM attempts member JOIN tasks task ON task.id=member.task_id
        WHERE member.id=NEW.attempt_id AND member.task_id=f.task_id AND task.project_id=a.project_id)
      AND (f.attempt_id=NEW.attempt_id OR (json_extract(a.scope_json,'$.schema')=2
        AND json_extract(a.scope_json,'$.preset')='build_and_review' AND EXISTS(SELECT 1 FROM single_agent_repair_receipts receipt
         JOIN single_agent_review_budgets budget ON budget.root_attempt_id=receipt.root_attempt_id
           AND budget.task_id=f.task_id AND budget.repair_attempt_id=receipt.child_attempt_id
         JOIN attempts child ON child.id=receipt.child_attempt_id AND child.parent_attempt_id=receipt.root_attempt_id
         JOIN workflow_run_bindings cb ON cb.attempt_id=child.id AND cb.parent_attempt_id=receipt.root_attempt_id
           AND cb.source_snapshot_id=receipt.snapshot_id AND cb.scope_hash=child.scope_hash
         JOIN rework_intents intent ON intent.id=receipt.rework_intent_id
           AND intent.parent_attempt_id=receipt.root_attempt_id AND intent.new_attempt_id=child.id
           AND intent.snapshot_id=receipt.snapshot_id AND intent.scope_hash=cb.scope_hash
           AND intent.configuration_hash IS child.configuration_hash
         JOIN single_agent_review_deliveries d ON d.id=receipt.delivery_id
           AND d.root_attempt_id=receipt.root_attempt_id AND d.attempt_id=receipt.root_attempt_id
           AND d.task_id=budget.task_id AND d.ordinal=1 AND d.state='finished'
           AND d.result_binding_id=receipt.result_binding_id AND d.snapshot_id=receipt.snapshot_id
           AND d.candidate_hash=receipt.candidate_hash
           AND d.definition_hash=json_extract(a.scope_json,'$.recipe.workflow_hash')
           AND d.reviewer_profile_revision_id=json_extract(a.scope_json,'$.reviewer_admission.profile_revision_id')
           AND d.reviewer_profile_hash=json_extract(a.scope_json,'$.reviewer_admission.profile_hash')
         JOIN workflow_result_bindings result ON result.id=receipt.result_binding_id
           AND result.attempt_id=receipt.root_attempt_id AND result.snapshot_id=receipt.snapshot_id
           AND result.candidate_hash=receipt.candidate_hash AND result.profile_binding_hash=d.profile_binding_hash
           AND result.selected_check_revision=d.selected_check_revision AND result.state='changes_requested'
         JOIN snapshots snapshot ON snapshot.id=receipt.snapshot_id AND snapshot.attempt_id=receipt.root_attempt_id
           AND snapshot.complete=1
         JOIN single_agent_review_results rejection ON rejection.delivery_id=d.id AND rejection.verdict='changes_requested'
         JOIN role_results report ON report.id=rejection.role_result_id AND report.outcome='review_complete'
           AND report.operation_id=rejection.operation_id AND report.session_id=d.session_id
           AND report.role_generation_id=d.role_generation_id AND report.consumed_at IS NOT NULL
           AND report.summary=rejection.summary
           AND json_extract(report.metadata_json,'$.delivery_id')=d.id
           AND json_extract(report.metadata_json,'$.result_binding_id')=receipt.result_binding_id
           AND json_extract(report.metadata_json,'$.candidate_hash')=receipt.candidate_hash
           AND json_extract(report.metadata_json,'$.verdict')='changes_requested'
           AND json_extract(report.metadata_json,'$.selected_check_revision')=d.selected_check_revision
           AND json_extract(report.metadata_json,'$.findings')=rejection.findings_json
         JOIN sessions session ON session.id=d.session_id AND session.role_generation_id=d.role_generation_id
           AND session.transcript_epoch=d.transcript_epoch AND session.native_session_id IS NOT NULL
           AND session.status='exited' AND session.resume_count=0
           AND json_extract(session.exit_json,'$.process_group_quiescent')=1
         JOIN role_generations generation ON generation.id=d.role_generation_id
           AND generation.attempt_id=receipt.root_attempt_id AND generation.role='single_agent_reviewer'
           AND generation.status='exited'
         JOIN role_credentials credential ON credential.id=d.credential_id AND credential.role_generation_id=generation.id
           AND credential.revoked_at IS NOT NULL
         JOIN execution_bindings execution ON execution.role_generation_id=generation.id
           AND execution.actor='single_agent_reviewer' AND execution.slot_key=generation.role
           AND execution.session_contract='fresh'
           AND execution.policy_hash=json_extract(a.scope_json,'$.reviewer_admission.policy_hash')
         JOIN operation_receipts operation ON operation.operation_id=report.operation_id
           AND operation.actor_key=generation.id AND operation.operation_kind='role_report'
           AND operation.request_hash=rejection.request_hash
         WHERE receipt.root_attempt_id=f.attempt_id AND receipt.child_attempt_id=NEW.attempt_id
           AND NOT EXISTS(SELECT 1 FROM sessions other WHERE other.id!=session.id
             AND other.provider=session.provider AND other.native_session_id=session.native_session_id))))
      AND f.stop_requested_at IS NOT NULL
      AND a.restore_invalidated_at IS NULL)
 OR (NEW.target_kind IN ('session','resume') AND NOT EXISTS(
    SELECT 1 FROM sessions s JOIN role_generations g ON g.id=s.role_generation_id
    WHERE s.id=NEW.session_id AND g.id=NEW.role_generation_id AND g.attempt_id=NEW.attempt_id
      AND s.schedule_occurrence_id=NEW.occurrence_id AND s.schedule_authorization_id=NEW.authorization_id
      AND ((NEW.target_kind='session' AND s.transcript_epoch=NEW.transcript_epoch
            AND s.resume_count=0 AND (NEW.process_identity_json IS NULL OR s.process_identity_json=NEW.process_identity_json))
        OR (NEW.target_kind='resume' AND EXISTS(SELECT 1 FROM resume_invocations r
            WHERE r.id=NEW.resume_invocation_id AND r.session_id=s.id
              AND r.transcript_epoch=NEW.transcript_epoch AND r.schedule_occurrence_id=NEW.occurrence_id
              AND r.schedule_authorization_id=NEW.authorization_id
              AND (NEW.process_identity_json IS NULL OR r.process_identity_json=NEW.process_identity_json))))))
 OR (NEW.target_kind='check' AND NOT EXISTS(SELECT 1 FROM check_runs c
    WHERE c.id=NEW.check_run_id AND c.attempt_id=NEW.attempt_id
      AND (NEW.process_identity_json IS NULL OR c.recovery_anchor_json=NEW.process_identity_json))))))
 OR (OLD.restore_invalidated_at IS NOT NULL AND OLD.restore_invalidated_at IS NOT NEW.restore_invalidated_at)
BEGIN SELECT RAISE(ABORT,'schedule stop target identity is immutable'); END;

CREATE TRIGGER schedule_stop_target_history_delete BEFORE DELETE ON recipe_schedule_stop_targets
BEGIN SELECT RAISE(ABORT,'schedule stop target history is immutable'); END;

CREATE TRIGGER state_revision_recipe_schedule_stop_targets_insert AFTER INSERT ON recipe_schedule_stop_targets
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_recipe_schedule_stop_targets_update AFTER UPDATE ON recipe_schedule_stop_targets
WHEN (OLD.status,OLD.observed_at,OLD.restore_invalidated_at)
 IS NOT (NEW.status,NEW.observed_at,NEW.restore_invalidated_at)
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_entry_identity_update BEFORE UPDATE ON knowledge_entries
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id OR OLD.created_at IS NOT NEW.created_at
BEGIN SELECT RAISE(ABORT,'knowledge entry identity is immutable'); END;

CREATE TRIGGER state_revision_knowledge_entry_insert AFTER INSERT ON knowledge_entries
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_knowledge_entry_update AFTER UPDATE ON knowledge_entries
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id OR OLD.version IS NOT NEW.version
 OR OLD.latest_draft_id IS NOT NEW.latest_draft_id OR OLD.approved_revision_id IS NOT NEW.approved_revision_id
 OR OLD.archived_at IS NOT NEW.archived_at OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER state_revision_knowledge_entry_delete AFTER DELETE ON knowledge_entries
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_revision_immutable_update BEFORE UPDATE ON knowledge_revisions
WHEN OLD.id IS NOT NEW.id OR OLD.entry_id IS NOT NEW.entry_id
 OR OLD.parent_revision_id IS NOT NEW.parent_revision_id OR OLD.body_json IS NOT NEW.body_json
 OR OLD.content_hash IS NOT NEW.content_hash OR OLD.created_at IS NOT NEW.created_at
BEGIN SELECT RAISE(ABORT,'knowledge revisions are immutable'); END;

CREATE TRIGGER knowledge_revision_immutable_delete BEFORE DELETE ON knowledge_revisions
BEGIN SELECT RAISE(ABORT,'knowledge revisions are immutable'); END;

CREATE TRIGGER state_revision_knowledge_revision_insert AFTER INSERT ON knowledge_revisions
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_event_immutable_update BEFORE UPDATE ON knowledge_events
WHEN OLD.id IS NOT NEW.id OR OLD.entry_id IS NOT NEW.entry_id
 OR OLD.revision_id IS NOT NEW.revision_id OR OLD.replaced_revision_id IS NOT NEW.replaced_revision_id
 OR OLD.kind IS NOT NEW.kind OR OLD.actor IS NOT NEW.actor
 OR OLD.entry_version IS NOT NEW.entry_version OR OLD.created_at IS NOT NEW.created_at
BEGIN SELECT RAISE(ABORT,'knowledge lifecycle events are immutable'); END;

CREATE TRIGGER knowledge_event_immutable_delete BEFORE DELETE ON knowledge_events
BEGIN SELECT RAISE(ABORT,'knowledge lifecycle events are immutable'); END;

CREATE TRIGGER state_revision_knowledge_event_insert AFTER INSERT ON knowledge_events
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER ledger_knowledge AFTER INSERT ON knowledge_events WHEN NEW.kind='approved' BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,created_at)
    SELECT k.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=k.project_id),
           'knowledge',NEW.id,NEW.created_at
    FROM knowledge_entries k WHERE k.id=NEW.entry_id;
END;

CREATE TRIGGER knowledge_observation_immutable_update BEFORE UPDATE ON knowledge_observations
WHEN OLD.id IS NOT NEW.id OR OLD.revision_id IS NOT NEW.revision_id
 OR OLD.observation_json IS NOT NEW.observation_json OR OLD.fingerprint IS NOT NEW.fingerprint
 OR OLD.checked_at IS NOT NEW.checked_at
BEGIN SELECT RAISE(ABORT,'knowledge observations are immutable'); END;

CREATE TRIGGER knowledge_observation_immutable_delete BEFORE DELETE ON knowledge_observations
BEGIN SELECT RAISE(ABORT,'knowledge observations are immutable'); END;

CREATE TRIGGER state_revision_knowledge_observation_insert AFTER INSERT ON knowledge_observations
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_receipt_immutable_update BEFORE UPDATE ON knowledge_operation_receipts
WHEN OLD.operation_id IS NOT NEW.operation_id OR OLD.project_id IS NOT NEW.project_id
 OR OLD.request_hash IS NOT NEW.request_hash OR OLD.result_json IS NOT NEW.result_json
 OR OLD.created_at IS NOT NEW.created_at
BEGIN SELECT RAISE(ABORT,'knowledge receipts are immutable'); END;

CREATE TRIGGER knowledge_receipt_immutable_delete BEFORE DELETE ON knowledge_operation_receipts
BEGIN SELECT RAISE(ABORT,'knowledge receipts are immutable'); END;

CREATE TRIGGER state_revision_knowledge_receipt_insert AFTER INSERT ON knowledge_operation_receipts
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_manifest_immutable_update BEFORE UPDATE ON knowledge_manifests
WHEN OLD.id IS NOT NEW.id OR OLD.project_id IS NOT NEW.project_id
 OR OLD.attempt_id IS NOT NEW.attempt_id
 OR OLD.manifest_json IS NOT NEW.manifest_json OR OLD.manifest_hash IS NOT NEW.manifest_hash
 OR OLD.created_at IS NOT NEW.created_at
BEGIN SELECT RAISE(ABORT,'knowledge manifests are immutable'); END;

CREATE TRIGGER knowledge_manifest_immutable_delete BEFORE DELETE ON knowledge_manifests
BEGIN SELECT RAISE(ABORT,'knowledge manifests are immutable'); END;

CREATE TRIGGER state_revision_knowledge_manifest_insert AFTER INSERT ON knowledge_manifests
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER knowledge_manifest_item_immutable_update BEFORE UPDATE ON knowledge_manifest_items
WHEN OLD.manifest_id IS NOT NEW.manifest_id OR OLD.position IS NOT NEW.position
 OR OLD.entry_id IS NOT NEW.entry_id OR OLD.revision_id IS NOT NEW.revision_id
BEGIN SELECT RAISE(ABORT,'knowledge manifest items are immutable'); END;

CREATE TRIGGER knowledge_manifest_item_immutable_delete BEFORE DELETE ON knowledge_manifest_items
BEGIN SELECT RAISE(ABORT,'knowledge manifest items are immutable'); END;

CREATE TRIGGER state_revision_knowledge_manifest_item_insert AFTER INSERT ON knowledge_manifest_items
BEGIN UPDATE state_revision SET revision=revision+1; END;

CREATE TRIGGER ledger_no_update BEFORE UPDATE ON project_ledger
BEGIN SELECT RAISE(ABORT,'Ledger history is immutable'); END;

CREATE TRIGGER ledger_no_delete BEFORE DELETE ON project_ledger
BEGIN SELECT RAISE(ABORT,'Ledger history is immutable'); END;

CREATE TRIGGER lesson_proposal_immutable BEFORE UPDATE ON lesson_proposals
BEGIN SELECT RAISE(ABORT,'Immutable lesson proposal'); END;

CREATE TRIGGER lesson_evidence_immutable BEFORE UPDATE ON lesson_evidence
BEGIN SELECT RAISE(ABORT,'Immutable lesson evidence'); END;

CREATE TRIGGER lesson_selection_immutable BEFORE UPDATE ON lesson_selections
BEGIN SELECT RAISE(ABORT,'Immutable lesson selection'); END;

CREATE TRIGGER project_memory_insert AFTER INSERT ON project_memory
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER project_memory_update AFTER UPDATE ON project_memory
WHEN OLD.revision IS NOT NEW.revision OR OLD.enabled IS NOT NEW.enabled
    OR OLD.generation IS NOT NEW.generation
BEGIN UPDATE state_revision SET revision=revision+1 WHERE singleton=1; END;

CREATE TRIGGER lesson_proof_immutable BEFORE UPDATE ON lesson_proofs
BEGIN SELECT RAISE(ABORT,'Immutable lesson proof'); END;

CREATE TRIGGER lesson_proof_retained BEFORE DELETE ON lesson_proofs
BEGIN SELECT RAISE(ABORT,'Immutable lesson proof'); END;

CREATE TRIGGER state_revision_instance_settings_insert AFTER INSERT ON instance_settings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_instance_settings_update AFTER UPDATE ON instance_settings
WHEN OLD.singleton IS NOT NEW.singleton OR OLD.version IS NOT NEW.version
  OR OLD.auto_resume_eligible IS NOT NEW.auto_resume_eligible
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_instance_settings_delete AFTER DELETE ON instance_settings
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_controls_insert AFTER INSERT ON controls
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_controls_update AFTER UPDATE ON controls
WHEN OLD.id IS NOT NEW.id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id OR OLD.kind IS NOT NEW.kind
  OR OLD.state IS NOT NEW.state OR OLD.expected_version IS NOT NEW.expected_version
  OR OLD.payload_json IS NOT NEW.payload_json OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
  OR OLD.requested_operation_id IS NOT NEW.requested_operation_id
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_controls_delete AFTER DELETE ON controls
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_recovery_records_insert AFTER INSERT ON recovery_records
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_recovery_records_update AFTER UPDATE ON recovery_records
WHEN OLD.id IS NOT NEW.id OR OLD.session_id IS NOT NEW.session_id
  OR OLD.attempt_id IS NOT NEW.attempt_id OR OLD.state IS NOT NEW.state
  OR OLD.process_identity_json IS NOT NEW.process_identity_json
  OR OLD.detail_json IS NOT NEW.detail_json OR OLD.resolved_at IS NOT NEW.resolved_at
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_recovery_records_delete AFTER DELETE ON recovery_records
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_restart_candidates_insert AFTER INSERT ON restart_candidates
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_restart_candidates_update AFTER UPDATE ON restart_candidates
WHEN OLD.session_id IS NOT NEW.session_id OR OLD.attempt_id IS NOT NEW.attempt_id
  OR OLD.task_id IS NOT NEW.task_id OR OLD.source IS NOT NEW.source
  OR OLD.state IS NOT NEW.state OR OLD.reason IS NOT NEW.reason
  OR OLD.requested_by IS NOT NEW.requested_by OR OLD.result_json IS NOT NEW.result_json
  OR OLD.created_at IS NOT NEW.created_at OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_restart_candidates_delete AFTER DELETE ON restart_candidates
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_audit_events_insert AFTER INSERT ON audit_events
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_audit_events_update AFTER UPDATE ON audit_events
WHEN OLD.id IS NOT NEW.id OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.actor_kind IS NOT NEW.actor_kind OR OLD.actor_id IS NOT NEW.actor_id
  OR OLD.event_code IS NOT NEW.event_code OR OLD.entity_kind IS NOT NEW.entity_kind
  OR OLD.entity_id IS NOT NEW.entity_id OR OLD.old_version IS NOT NEW.old_version
  OR OLD.new_version IS NOT NEW.new_version OR OLD.detail_json IS NOT NEW.detail_json
  OR OLD.created_at IS NOT NEW.created_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_audit_events_delete AFTER DELETE ON audit_events
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER ledger_decision AFTER INSERT ON audit_events
WHEN NEW.entity_kind='task' AND NEW.actor_kind='human' AND NEW.event_code='human.command.applied' BEGIN
    INSERT INTO project_ledger(project_id,sequence,kind,source_id,task_id,created_at)
    SELECT t.project_id,(SELECT coalesce(max(sequence),0)+1 FROM project_ledger WHERE project_id=t.project_id),
           'decision',NEW.id,t.id,NEW.created_at
    FROM tasks t WHERE t.id=NEW.entity_id AND t.lifecycle!='validation';
END;

CREATE TRIGGER state_revision_attention_observations_insert AFTER INSERT ON attention_observations
WHEN NEW.state='open'
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_attention_observations_update AFTER UPDATE ON attention_observations
WHEN (OLD.state='open') IS NOT (NEW.state='open')
  OR (NEW.state='open' AND (
    OLD.id IS NOT NEW.id OR OLD.entity_kind IS NOT NEW.entity_kind
    OR OLD.entity_key IS NOT NEW.entity_key OR OLD.kind IS NOT NEW.kind
    OR OLD.task_id IS NOT NEW.task_id OR OLD.attempt_id IS NOT NEW.attempt_id
    OR OLD.role IS NOT NEW.role OR OLD.lane_id IS NOT NEW.lane_id
    OR OLD.role_generation_id IS NOT NEW.role_generation_id
    OR OLD.session_id IS NOT NEW.session_id OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
    OR OLD.source_id IS NOT NEW.source_id OR OLD.evidence_json IS NOT NEW.evidence_json
    OR OLD.uncertain IS NOT NEW.uncertain OR OLD.recurrence_count IS NOT NEW.recurrence_count
    OR OLD.last_counted_result_id IS NOT NEW.last_counted_result_id
    OR OLD.opened_at IS NOT NEW.opened_at))
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_attention_observations_delete AFTER DELETE ON attention_observations
WHEN OLD.state='open'
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_history_pane_views_insert AFTER INSERT ON history_pane_views
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_history_pane_views_update AFTER UPDATE ON history_pane_views
WHEN OLD.id IS NOT NEW.id OR OLD.operation_id IS NOT NEW.operation_id
  OR OLD.request_hash IS NOT NEW.request_hash OR OLD.session_id IS NOT NEW.session_id
  OR OLD.role_generation_id IS NOT NEW.role_generation_id
  OR OLD.transcript_epoch IS NOT NEW.transcript_epoch
  OR OLD.high_water_sequence IS NOT NEW.high_water_sequence
  OR OLD.export_hash IS NOT NEW.export_hash OR OLD.service_boot_id IS NOT NEW.service_boot_id
  OR OLD.workspace_id IS NOT NEW.workspace_id OR OLD.surface_id IS NOT NEW.surface_id
  OR OLD.state IS NOT NEW.state OR OLD.failure_reason IS NOT NEW.failure_reason
  OR OLD.retry_allowed IS NOT NEW.retry_allowed OR OLD.created_at IS NOT NEW.created_at
  OR OLD.updated_at IS NOT NEW.updated_at
BEGIN UPDATE state_revision SET revision = revision + 1; END;

CREATE TRIGGER state_revision_history_pane_views_delete AFTER DELETE ON history_pane_views
BEGIN UPDATE state_revision SET revision = revision + 1; END;
