export type Role =
  | "manager"
  | "explorer"
  | "plan_reviewer"
  | "implementer"
  | "code_reviewer"
  | "final_verifier";
export type ExecutionActor = Role | "single_agent" | "single_agent_reviewer";
export const WORKFLOW_PROVIDERS = ["codex", "claude", "agy"] as const;
export type Provider = typeof WORKFLOW_PROVIDERS[number];
export const isWorkflowProvider = (value: unknown): value is Provider =>
  WORKFLOW_PROVIDERS.some((provider) => provider === value);
export function providerLabel(provider: string | null | undefined): string {
  switch (provider) {
    case "codex": return "Codex";
    case "claude": return "Claude";
    case "agy": return "Antigravity";
    default: return provider || "Agent";
  }
}

/** Translate service codes only. Comments, reports and raw evidence stay verbatim. */
export function workflowLabel(code: string): string {
  switch (code) {
    case "human":
    case "human_control": return "User";
    case "authenticated_human": return "Authenticated user";
    case "human_rule": return "User-created rule";
    case "authenticated_human_control": return "Authenticated user control";
    case "human_command": return "User action";
    case "human_annotation": return "Task note";
    case "human_guidance_edited": return "Guidance updated";
    case "human_abandoned_unconfirmed_delivery": return "Unconfirmed delivery abandoned";
    case "human.command.applied": return "Your change was applied";
    case "human.command.rejected": return "Your change was rejected";
    case "human_review": return "Review result";
    case "human_change": return "Change request";
    case "awaiting_human":
    case "awaiting_human_review":
    case "needs_human_review":
    case "workflow.awaiting_human_review": return "Awaiting your review";
    case "workflow.awaiting_human_plan_approval": return "Awaiting plan approval";
    case "workflow.awaiting_human_implementation_authorization": return "Awaiting permission to change files";
    case "human_plan_approval": return "Approve plan";
    case "human_implementation_authorization": return "Allow file changes";
    case "human_accept_or_rework": return "Accept result or request changes";
    case "restart.awaiting_human_authority": return "Awaiting your permission to restart";
    case "restart.human_hold": return "Restart requires your approval";
    case "restart.human_and_queue_holds": return "Restart approval and queue status";
    case "no_human_acceptance": return "No acceptance recorded";
    case "missing_or_ambiguous_human_acceptance": return "Acceptance is missing or unclear";
    default: return code;
  }
}

export interface ProtocolDescriptor {
  generation: number;
  server_version: string;
  instance_id: string;
  supported_features: string[];
}
export interface RoleConfig {
  provider: Provider;
  model: string;
  effort: string;
}
export interface ModelCatalogEntry {
  slug: string;
  display_name?: string;
  visibility?: string;
  efforts: string[];
}
export interface ModelCatalog {
  provider: Provider;
  state: "available" | "unavailable";
  advisory_only: true;
  fetched_at?: string;
  stale?: boolean;
  models: ModelCatalogEntry[];
  reason?: string;
}
export interface TripAdapter {
  kind?: string;
  provider?: string;
  capabilities?: Record<string, boolean>;
  [key: string]: unknown;
}
export interface TripSetupProfile {
  adapter: string;
  provider: Provider;
  model: string;
  effort: string;
  service_tier?: string | null;
  authority: "read-only" | "workspace-write";
  session: "retained" | "fresh";
}
export interface TripSetupProposal {
  workflow_storage?: "application";
  project_name: string;
  host_manager: RoleConfig;
  guidance: string[];
  documentation: { no_change_text: string; [key: string]: unknown };
  verification: { focused: string[]; broad: string[]; cleanup: string[] };
  verification_contracts: Record<string, Record<string, unknown>>;
  testing: { coverage: "minimal" | "moderate" | "extensive" };
  observability: { cmux: "auto" | "on" | "off" };
  roles: Record<Exclude<Role, "manager">, { profile: string }>;
  profiles: Record<string, TripSetupProfile>;
  adapters: { adapters: Record<string, TripAdapter>; [key: string]: unknown };
  agents_file: { relative_path: "AGENTS.md"; approved_content: string };
  local_exclude: { pattern: "/.local/trip-explorer/"; approved: boolean };
  canonical_migration?: {
    observed_kind: string;
    observation_hash: string;
    unresolved_conflicts: string[];
    resolutions: Record<string, string>;
  } | null;
}
export interface TripSetupSuggestion {
  project_name?: string;
  guidance?: string[];
  documentation?: { no_change_text: string };
  verification?: {
    focused?: string[];
    broad?: string[];
    cleanup?: string[];
  };
  agents_content?: string;
}
export interface TripProjectConfiguration {
  id: string;
  revision: number;
  state: string;
  configuration_hash: string;
  config: Record<string, unknown> & {
    guidance?: string[];
    documentation?: Record<string, unknown>;
    verification?: TripSetupProposal["verification"];
    testing?: { coverage?: string };
    observability?: Record<string, unknown>;
    roles?: Record<string, { profile: string }>;
    profiles?: Record<string, TripSetupProfile>;
  };
  adapters: TripSetupProposal["adapters"];
  preflight: { status: string; receipt_count: number };
  verification: TripSetupProposal["verification"];
  created_at: string;
  activated_at?: string | null;
}
export type TripReadiness =
  | "not_initialized"
  | "setup_in_progress"
  | "ready"
  | "needs_upgrade_review"
  | "invalid"
  | "recovery_required";
export interface TripProjectState {
  setup_storage?: "application";
  bundled_version?: string;
  readiness: TripReadiness;
  reason: string;
  detected_installation: string;
  setup_operation_id?: string | null;
  active_config_revision_id?: string | null;
  workflow_id?: string | null;
  package_version?: string | null;
  upstream_source_hash?: string | null;
  overlay_hash?: string | null;
  manifest_hash?: string | null;
  activated_at?: string | null;
  updated_at?: string | null;
  detected?: Record<string, unknown> & {
    kind?: string;
    conflicts?: string[];
    partial_paths?: string[];
    alternate_roots?: string[];
    observation_hash?: string;
    configuration?: Record<string, unknown>;
    adapters?: TripSetupProposal["adapters"];
    configuration_error?: string;
  };
  configuration?: TripProjectConfiguration | null;
}
export interface TripSetupSelection {
  role: Role;
  selection_state: "selected" | "unselected";
  profile?: RoleConfig | TripSetupProfile | null;
  profile_hash?: string | null;
  current_adapter_hash?: string | null;
  selected_at?: string | null;
  compatibility?: CompatibilityExplanation | null;
}
export interface TripSetupProbeReceipt {
  id: string;
  profile_id: string;
  profile_hash: string;
  provider: Provider;
  role: Role;
  authority: "read-only" | "workspace-write";
  session_mode: "retained" | "fresh";
  generation_id: string;
  result: string;
  model_evidence: string;
  evidence: Record<string, unknown>;
  created_at: string;
  capability_key?: string | null;
  adapter_hash?: string | null;
  reused_from_receipt_id?: string;
}
export interface TripSetupSession {
  id: string;
  attempt_id: string;
  role: Role;
  provider: Provider;
  generation: number;
  lane_id: string;
  status: string;
  launch_state: string;
  launch_error?: string | null;
  readiness: string;
  capture_state: string;
  has_native_session: boolean;
  resume_count: number;
  updated_at: string;
  cmux_surface?: CmuxSessionSurface | null;
  input_control?: ActiveInputControl | null;
}
export interface ActiveInputControl {
  owner_kind: "human";
  expires_at: string;
}
export interface TripSetupRecovery {
  record_id: string;
  session_id: string;
  attempt_id: string;
  task_id: string;
  task_version: number;
  role: Role;
  validation_cell:
    | "trip_setup_discovery"
    | "trip_setup_probe"
    | "trip_runtime_probe";
  state: "attention_required";
  session_status: string;
  attempt_status: string;
  task_attention: string;
  runtime_admission_id?: string | null;
  ownership_state: "recorded_process_verification_required";
  created_at: string;
  updated_at: string;
}
export interface RuntimeProbeState {
  role: Role;
  qualification_contract?: unknown;
  settings_revision?: number | null;
  profile: RoleConfig & Record<string, unknown>;
  profile_hash: string;
  project_config_revision_id: string;
  project_configuration_hash: string;
  adapter: string;
  adapter_hash: string;
  capability_key: string;
  nonce: string;
  state: string;
  session_id?: string | null;
  capability_id?: string | null;
  failure_reason?: string | null;
  failure_category?: string | null;
  published_at?: string | null;
  attempt_id?: string | null;
  workspace_path?: string | null;
  session_status?: string | null;
  readiness?: string | null;
  hook_trust?: string | null;
  has_native_session: boolean;
  cmux_surface?: CmuxSessionSurface | null;
}
export interface RuntimeAdmissionState {
  id: string;
  qualification_contract?: unknown;
  project_id?: string;
  task_id?: string | null;
  scope_hash: string;
  state: string;
  fresh_call_count: number;
  authorized_at?: string | null;
  failure_reason?: string | null;
  failure_category?: string | null;
  probes: RuntimeProbeState[];
  created_at?: string;
  updated_at?: string;
  probe_state?: string;
  session_id?: string | null;
  session_status?: string | null;
  readiness?: string | null;
  hook_trust?: string | null;
  has_native_session?: boolean;
}
export interface DiagnosticsRuntimeBinding {
  project_id: string;
  setup_operation_id: string;
  role: Role;
  /** Hash of the selected setup row. */
  profile_hash: string;
  /** Hash of the profile representation recorded by the published runtime probe. */
  runtime_profile_hash: string;
  project_config_revision_id: string;
  adapter_hash: string;
  capability_id: string;
  capability_key: string;
}
export interface TripSetupState {
  setup_operation_id: string;
  project_id: string;
  state:
    | "discovery"
    | "draft"
    | "probing"
    | "preflight_complete"
    | "finalized"
    | "install_authorized"
    | "applying"
    | "activated"
    | "workspace_recovery_required"
    | "recovery_required"
    | "aborted"
    | "superseded";
  proposal_hash?: string | null;
  selected_profiles_hash?: string | null;
  approved_preimages_hash?: string | null;
  final_source_set_hash?: string | null;
  approved_source_set_hash?: string | null;
  finalized_at?: string | null;
  supersedes_setup_operation_id?: string | null;
  fixture_project_id?: string | null;
  validation_task_id?: string | null;
  discovery_attempt_id?: string | null;
  probe_attempt_id?: string | null;
  discovery_status?: TripSetupAttemptState | null;
  probe_status?: TripSetupAttemptState | null;
  manager_control?: TripSetupManagerControl | null;
  target_inventory: Record<string, unknown>;
  proposal?: TripSetupProposal | null;
  destination_preview?:
    | Array<{
      relative_path: string;
      preimage_sha256?: string | null;
      source_sha256: string;
    }>
    | null;
  destination_preview_error?: string | null;
  final_files: Array<{
    relative_path: string;
    source_sha256: string;
    preimage_sha256?: string | null;
    content: string;
    preimage_content?: string | null;
  }>;
  installation_source_binding_complete: boolean;
  installation_source_binding_reason: string;
  selected_profiles: (TripSetupSelection & {
    current_runtime_binding?: { capability_id: string; capability_key: string } | null;
  })[];
  probe_receipts: TripSetupProbeReceipt[];
  sessions: TripSetupSession[];
  recoveries?: TripSetupRecovery[];
  continuation_actions?: ContinuationAction[];
  runtime_admissions: RuntimeAdmissionState[];
  agents_file: {
    exists?: boolean;
    content?: string;
    sha256?: string;
    error?: string;
  };
  probe_authorized_at?: string | null;
  install_authorized_at?: string | null;
  error?: string | null;
  created_at: string;
  updated_at: string;
}
export interface TripSetupAttemptState {
  attempt_id: string;
  phase: string;
  status: string;
  workspace_state?: string | null;
  issued_permits: number;
  consumed_permits: number;
  updated_at: string;
}
export interface TripSetupManagerControl {
  hold?: {
    id: string;
    state: string;
    requested_operation_id?: string | null;
    created_at: string;
    updated_at: string;
  } | null;
  current?: RoleConfig | null;
  requested?: RoleConfig | null;
  effective?: RoleConfig | null;
  interrupt_requested: boolean;
  quiescent: boolean;
  next_action: {
    action: "stop" | "retry_stop" | "waiting" | "change" | "launch" | "none";
    reason: string;
  };
}
export interface TripIntegrationRequest {
  id: string;
  state: "requested" | "dispatched";
  capsule: {
    ordered_lanes: string[];
    merge_strategy: unknown;
    verification_boundary: unknown;
    [key: string]: unknown;
  };
  requested_by_generation_id: string;
  created_at: string;
  dispatched_at?: string | null;
}
export interface TripLaneState {
  id: string;
  attempt_id: string;
  lane_key: string;
  owned_paths: string[];
  shared_paths: string[];
  protected_paths: string[];
  dependencies: string[];
  source_hashes: Record<string, string>;
  frozen_seams_hash: string;
  required: boolean | number;
  state: "admitted" | "active" | "yielded";
  effective_generation_id?: string | null;
  pending_settings_revision?: number | null;
  yielded_at?: string | null;
  receipt: Record<string, unknown>;
  integration_request?: TripIntegrationRequest | null;
}
export interface TripExplorerState {
  id: string;
  attempt_id: string;
  stage: "planning" | "rescue" | "final";
  trigger: string;
  activated: boolean;
  census: Record<string, unknown>;
  limits: Record<string, unknown>;
  candidate_hash: string | null;
  role_generation_id: string | null;
  outcome: Record<string, unknown> | null;
  additional_authorization: {
    id: string;
    stage: "rescue";
    justification: string;
    authorized_at: string;
    consumed_at: string | null;
  } | null;
  created_at: string;
}
export interface TripVerificationCheck {
  id: string;
  project_id: string;
  config_revision_id: string;
  check_key: string;
  category: "focused" | "broad" | "cleanup";
  command_kind: "structured_argv" | "exact_shell";
  executable?: string | null;
  arguments?: string[] | null;
  shell_command?: string | null;
  cwd: string;
  timeout_seconds: number;
  acceptance_rows: unknown[];
  relevant_inputs: string[];
  invalidation: Record<string, unknown>;
  original_text: string;
  enabled: boolean | number;
}
export interface TripTaskVerification {
  attempt_id: string;
  selected_revision: number;
  check_id: string;
  required: boolean;
  candidate_hash?: string | null;
  exact_command_hash: string;
  scope_hash?: string | null;
  command: {
    kind: "structured_argv" | "exact_shell";
    executable?: string | null;
    arguments?: string[] | null;
    shell?: string | null;
    cwd: string;
  };
  authorization: {
    family_compatible?: boolean;
    coverage_explanation?: string;
    once_available: boolean;
    reusable: boolean;
    family: boolean;
    authorized: boolean;
    action_state: "actionable" | "current_receipt" | "inactive";
    inactive_reason?: string | null;
    state:
      | "pending"
      | "denied"
      | "approved_once"
      | "approved_exact"
      | "approved_family";
    source: "service_check";
    family_preview?: Record<string, unknown> | null;
    family_unavailable_reason?: string | null;
    matching_rule?: {
      id: string;
      revision: number;
      display_family: string;
      source: "service_check";
    } | null;
  };
  latest_run?: CheckRun | null;
}
export interface Project {
  id: string;
  display_name: string;
  repository_path: string;
  repository_identity: string;
  base_revision: string;
  queue_paused: boolean;
  version: number;
  settings: Record<string, unknown>;
  trip?: TripProjectState;
}
export interface ProfileSet {
  id: string;
  project_id: string;
  name: string;
  version: number;
  archived: boolean;
  revision: number;
  revision_id: string;
  roles: Record<Role, RoleConfig>;
  config_revision_id: string;
  configuration_hash: string;
}
export interface TaskRecipe {
  family?: WorkflowFamily;
  preset?: SingleAgentPreset;
  definition_id?: string | null;
  execution_config_revision_id?: string | null;
  primary_profile_revision_id?: string | null;
  reviewer_profile_revision_id?: string | null;
  revisions?: Array<{ id: string; revision: number; family: WorkflowFamily; preset: SingleAgentPreset; definition_id: string | null; execution_config_revision_id: string | null; primary_profile_revision_id: string | null; reviewer_profile_revision_id: string | null; workflow_version: string; workflow_hash: string }>;
  id: string;
  project_id: string;
  name: string;
  version: number;
  archived: boolean;
  revision: number;
  revision_id: string;
  title: string;
  description: string;
  acceptance_criteria: string[];
  priority: number;
  profile_revision_id: string | null;
  required_check_ids: string[];
  config_revision_id: string | null;
  configuration_hash: string;
  workflow_version: string;
  workflow_hash: string;
}
export interface RecipeScheduleExecutionLimits {
  max_occurrences: number;
  max_invocations_per_occurrence: number;
  max_runtime_seconds: number;
  start_window_seconds: number;
}
export interface RecipeSchedulePreviewRequest {
  project_id: string;
  schedule_id: string;
  expected_version: number;
  limits: RecipeScheduleExecutionLimits;
  knowledge_selection: KnowledgeSelection[];
}
export interface RecipeScheduleScopeBase {
  project_id: string;
  schedule_id: string;
  recipe_revision_id: string;
  recipe: { id: string; revision: number; title: string; description: string; acceptance_criteria: string[]; priority: number; definition_id: string; workflow_version: string; workflow_hash: string };
  admission: RecipeScheduleAdmission;
  knowledge: KnowledgePreview;
  cadence: "daily" | "weekly";
  anchor_utc: string;
  limits: RecipeScheduleExecutionLimits;
  deadline_stop_policy: "interrupt_then_identity_verified_force_stop_within_runtime";
}
export interface RecipeScheduleAdmission {
  project_id: string; repository_identity: string; repository_path: string; base_revision: string;
  execution_config_revision_id: string; execution_config_hash: string; profile_revision_id: string; profile_hash: string;
  provider: Provider; policy_hash: string; adapter_hash: string; admission_id: string; prepared_scope_hash: string;
  capability_key: string; capability_id: string; capability_proof_hash: string; native_identity_hash: string;
  effective_policy_hash: string | null; guidance: Array<{ path: string; sha256: string; bytes: number }>;
}
export type RecipeScheduleScope =
  | (RecipeScheduleScopeBase & { schema: 1 })
  | (RecipeScheduleScopeBase & {
      schema: 2;
      workspace_mode: "isolated_worktree";
      admission: RecipeScheduleAdmission & { session_contract: "retained" };
      check_ids: string[];
      check_execution_policy: "per_candidate_human_authorization";
      writer_resume_policy: "explicit_retained_only_within_allowance";
      human_request_changes_policy: "separate_draft_and_new_grant_required";
    } & (
      | { preset: "single_agent"; reviewer_admission: null; max_repair_attempts: 0 }
      | { preset: "build_and_review"; reviewer_admission: RecipeScheduleAdmission & { session_contract: "fresh" }; max_repair_attempts: 1 }
    ));
export interface ScheduleOccurrenceStopIntent {
  project_id: string; schedule_id: string; expected_version: number;
  occurrence_id: string; authorization_id: string;
}
export interface RecipeScheduleExecutionPreview { scope: RecipeScheduleScope; digest: string; expected_version: number }
export interface ScheduleStopBinding {
  occurrence_id: string; authorization_id: string; attempt_id: string; session_id: string;
  resume_invocation_id: string | null; role_generation_id: string; transcript_epoch: string;
  process: { pid: number; process_group_id: number; native_start_marker: string; observed_started_at: string } | null;
}
export type ScheduleExecutionCommand =
  | { kind: "request_recipe_schedule_occurrence_stop"; operation_id: string; intent: ScheduleOccurrenceStopIntent }
  | { kind: "authorize_recipe_schedule_execution"; operation_id: string; request: RecipeSchedulePreviewRequest; preview_digest: string }
  | { kind: "stop_recipe_schedule_occurrence"; operation_id: string; project_id: string; schedule_id: string; expected_version: number; binding: ScheduleStopBinding };
export type RecipeScheduleOutcome = "task_created" | "skipped_ineligible" | "missed" | "waiting" | "held" | "reserved" | "running" | "stop_requested" | "review_ready" | "finished" | "recovery_required";
export interface RecipeScheduleOccurrence {
  id: string; authorization_id: string | null; scheduled_for_utc: string;
  task_id: string | null; attempt_id: string | null; outcome: RecipeScheduleOutcome; reason: string | null;
  allowance_reserved: boolean | 0 | 1; invocations_spent: number; runtime_deadline_utc: string | null;
  stop_binding?: ScheduleStopBinding | null;
  stop_intent?: ScheduleOccurrenceStopIntent | null;
  stop_intent_available?: boolean;
  stop_intent_reason?: string | null;
  stop_requested_at?: string | null;
  stop_reason?: string | null;
}
export interface RecipeSchedule {
  mode?: "create_draft" | "run_authorized_research" | "run_authorized_recipe";
  active_authorization_id?: string | null;
  execution_intake_enabled?: boolean;
  execution_authorization_supported?: boolean;
  execution_authorization_reason?: string;
  execution_qualification_state?: "preview_required" | "unsupported";
  authorization?: (RecipeScheduleExecutionLimits & {
    id: string; scope_hash: string; scope: RecipeScheduleScope; created_at: string;
    revoked_at: string | null; restore_invalidated_at: string | null;
    reserved_occurrences: number; remaining_occurrences: number;
  }) | null;
  occurrences?: RecipeScheduleOccurrence[];
  recipe_family?: WorkflowFamily;
  recipe_preset?: SingleAgentPreset;
  id: string;
  project_id: string;
  name: string;
  version: number;
  archived: boolean;
  paused: boolean;
  recipe_revision_id: string;
  recipe_name: string;
  recipe_config_revision_id: string;
  recipe_archived: boolean;
  cadence: "daily" | "weekly";
  anchor_utc: string;
  next_fire_utc: string | null;
  last_fire: null | {
    scheduled_for_utc: string;
    outcome: RecipeScheduleOutcome;
    task_id: string | null;
    reason: string | null;
    missed_first_utc: string | null;
    missed_last_utc: string | null;
    missed_count: number;
  };
}
export interface Review {
  id: string;
  kind: string;
  candidate_hash: string;
  delivery_state: string;
  verdict?: string;
  feedback?: string;
  session_id?: string;
  role_generation_id?: string;
  settings_revision?: number;
  ambiguity_state?: string;
}
export interface Attempt {
  id: string;
  phase: string;
  status: string;
  base_revision: string;
  /** Changes when the attempt's plans, reports or review state change. */
  content_revision?: string;
  plan_hash?: string;
  plan?: string;
  candidate_hash?: string;
  accepted_snapshot_id?: string;
  parent_attempt_id?: string;
  workflow_version?: string;
  workflow_hash?: string;
  structured_plan_id?: string | null;
  selected_checks_revision?: number;
  manager_conformance_revision?: number;
  final_repair_round?: number;
  legacy_migration_required?: boolean | number;
  human_acceptance_at?: string | null;
}
export interface Snapshot {
  id: string;
  attempt_id: string;
  kind: string;
  manifest_hash: string;
  manifest: Record<string, unknown>;
  complete: boolean;
  created_at: string;
  original_base?: string;
  candidate_head?: string;
  source_role_generation_id?: string;
  source_settings_revision?: number;
  workspace_id?: string;
  workspace_hash?: string;
}
export interface ReviewBudget {
  id: string;
  attempt_id: string;
  kind: string;
  initial_allowance: number;
  extension_allowance: number;
  spent: number;
  remaining: number;
  version: number;
}
export interface Task {
  knowledge?: TaskKnowledge;
  observed_usage?: ObservedUsage | null;
  /** Absent for tasks without a workflow selection, which are TRIP. */
  workflow?: TaskWorkflow;
  id: string;
  project_id: string;
  title: string;
  description: string;
  acceptance_criteria: string[];
  priority: number;
  manual_order: number;
  lifecycle: string;
  attention: string;
  version: number;
  archived: boolean;
  can_archive: boolean;
  draft_deletion?: { allowed: boolean; reason: string | null } | null;
  recipe_provenance?: null | {
    family?: WorkflowFamily;
    preset?: SingleAgentPreset;
    definition_id?: string | null;
    execution_config_revision_id?: string | null;
    primary_profile_revision_id?: string | null;
    reviewer_profile_revision_id?: string | null;
    recipe_id: string;
    recipe_name: string;
    recipe_revision_id: string;
    recipe_revision: number;
    profile_revision_id: string | null;
    required_check_ids: string[];
    config_revision_id: string | null;
    configuration_hash: string;
    workflow_version: string;
    workflow_hash: string;
    schedule_id: string | null;
    scheduled_for_utc: string | null;
  };
  permission_waiting: boolean;
  /** Null for tasks created through a workflow selection. */
  role_overrides: Partial<Record<Role, RoleConfig>> | null;
  dependencies: Array<Record<string, unknown>>;
  active_attempt?: Attempt;
  /** Absent from older services and for finished tasks. */
  progress?: TaskProgress | null;
  role_settings: Array<
    {
      id: string;
      role: Role;
      revision: number;
      config: RoleConfig;
      effective_generation_id?: string;
      activation?: {
        id: string;
        source: "task_override";
        profile_hash: string;
        project_config_revision_id: string;
        project_configuration_hash: string;
        adapter: string;
        adapter_hash: string;
        capability_id: string;
        capability_key: string;
        capability_proof_hash: string;
        activated_at: string;
      } | null;
    }
  >;
  reviews: Review[];
  snapshots: Snapshot[];
  review_budgets: ReviewBudget[];
  legacy: Record<string, unknown>;
}
export type NativeTurnFailureKind =
  | "authentication_failed" | "oauth_org_not_allowed" | "account_on_hold"
  | "verification_required" | "billing_error" | "rate_limit" | "overloaded" | "usage_limit_exceeded"
  | "invalid_request" | "model_not_found" | "server_error" | "max_output_tokens"
  | "cloud_credential_error" | "unknown";
export interface NativeTurnFailure {
  hook_event_id: string;
  kind: NativeTurnFailureKind;
  provider_error: string;
  details: string | null;
  observed_at: string;
}
export interface NativeTurn {
  accepted_hook_event_id: string | null;
  accepted_at: string | null;
  failure: NativeTurnFailure | null;
}
export interface NativePrompt {
  hook_event_id: string;
  kind: "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input";
  observed_at: string;
  dismissed?: boolean;
  dismissal?: NativePromptDismissal | null;
}
export interface NativePromptDismissal {
  task_id: string;
  attempt_id: string;
  session_id: string;
  role_generation_id: string;
  transcript_epoch: string;
  accepted_hook_event_id: string | null;
  raw_wait_start_hook_event_id: string | null;
  displayed_boundary_hook_event_id: string;
}
export interface FailedSessionStopBinding {
  task_id: string;
  attempt_id: string;
  expected_task_version: number;
  session_id: string;
  role_generation_id: string;
  transcript_epoch: string;
  process_identity: {
    pid: number;
    process_group_id: number;
    native_start_marker: string;
    observed_started_at: string;
  };
  accepted_hook_event_id: string | null;
  failure_source: ProviderFailureSource;
}
export type ProviderFailureSource =
  | { source: "failure_hook"; failure_hook_event_id: string; history_observation_id?: never }
  | { source: "codex_history"; history_observation_id: string; failure_hook_event_id?: never };
export type ProviderFailureAttribution =
  | "prompt_id_matched"
  | "arrival_order"
  | "startup_invocation"
  | "accepted_turn_history";
export type ProviderFailureHold = ProviderFailureSource & {
  id: string;
  task_id: string;
  task_version: number;
  attempt_id: string;
  session_id: string;
  role_generation_id: string;
  transcript_epoch: string;
  accepted_hook_event_id: string | null;
  kind: NativeTurnFailureKind;
  attribution: ProviderFailureAttribution;
  cause: string;
  remedy: string;
  created_at: string;
  /** End of LLMRelay's own cooldown, never the provider's reset time. */
  expires_at: string | null;
};
export type ProviderFailureHoldRelease =
  | "released"
  | "already_released"
  | "expired"
  | "superseded";
export interface ObservedUsageCounters {
  input_tokens: number;
  cached_input_tokens: number;
  cache_write_input_tokens: number | null;
  output_tokens: number;
  reasoning_output_tokens: number;
  total_tokens: number;
}

export interface ObservedUsage {
  status: "observed" | "unavailable" | "invalid";
  partial: boolean;
  counters: ObservedUsageCounters | null;
  observed_responses: number | null;
  source: string;
  last_observed_at: string | null;
  reason: string | null;
}

export type RoleGenerationStatus =
  | "launch_reserved"
  | "running"
  | "stopping"
  | "exited"
  | "launch_failed"
  | "recovery_required"
  | "replaced"
  | "revoked";
export interface Session {
  observed_usage?: { current_turn: ObservedUsage; session: ObservedUsage } | null;
  id: string;
  role_generation_id: string;
  provider: Provider;
  status: string;
  launch_state?: string;
  launch_error?: string | null;
  exit_code?: number | null;
  exit_success?: boolean | 0 | 1 | null;
  exit_status?: string | null;
  exit_reason?: string | null;
  process_group_quiescent?: boolean | number | null;
  native_session_id?: string;
  validation_cell?:
    | "trip_setup_discovery"
    | "trip_setup_probe"
    | "trip_runtime_probe"
    | null;
  runtime_admission_id?: string | null;
  readiness: string;
  capture_state: string;
  updated_at: string;
  task_id: string;
  attempt_id: string;
  role: ExecutionActor;
  generation: number;
  /** Absent from older services; consumers treat absence as not switchable. */
  generation_status?: RoleGenerationStatus;
  /**
   * A newer effective generation of the same role and lane exists, so this
   * session can no longer be switched or probed. Absent from older services.
   */
  has_newer_generation?: boolean | number;
  transcript_epoch?: string;
  process_identity?: Record<string, unknown> | null;
  interrupt_requested_at?: string | null;
  config_revision: number;
  lane_id?: string;
  setup_operation_id?: string | null;
  workflow_version?: string;
  workflow_hash?: string;
  role_prompt_hash?: string;
  launch: {
    model: string;
    effort: string;
    permission_policy: string;
    security_policy: Record<string, unknown>;
  };
  /** Whether the session reported its result in its latest run. */
  reported_in_latest_invocation?: boolean | number;
  latest_invocation_report?: {
    id: string;
    outcome: string;
    created_at: string;
    consumed_at: string | null;
  } | null;
  native_turn?: NativeTurn | null;
  native_prompt?: NativePrompt | null;
  /** Absent on older services. A false value still permits viewing output. */
  terminal_input_supported?: boolean;
  failed_session_stop?: FailedSessionStopBinding | null;
  failure_stop_fenced?: boolean;
  failure_stop_pause?: { control_id: string; state: string } | null;
  /** Holds that still restrict this role, whether or not the session runs. */
  provider_failure_holds?: ProviderFailureHold[];
  cmux_surface?: CmuxSessionSurface | null;
  input_control?: ActiveInputControl | null;
}
export interface CmuxSessionSurface {
  id: string;
  task_workspace_id: string;
  workspace_id?: string | null;
  surface_id?: string | null;
  binding_revision: number;
  surface_state: "opening" | "open" | "failed" | "unknown" | "lost" | "retired";
  attachment_state: "pending" | "live" | "ended" | "failed";
  desired_input_state: "view_only" | "control";
  actual_input_state: "view_only" | "control" | "blocked" | "lost";
  control_revision: number;
  applied_revision: number;
  last_error?: string | null;
  updated_at: string;
}
export type CmuxViewState =
  | "pending"
  | "control"
  | "view_only"
  | "blocked"
  | "unknown"
  | "unknown_live"
  | "lost"
  | "failed"
  | "recorded_output";
export type CmuxKeyboardControlAction = "acquire" | "release";
export interface TranscriptFrame {
  epoch: string;
  sequence: number;
  captured_at: string;
  encoding: "base64" | "utf8";
  data: string;
  gap: boolean;
}
export interface TranscriptPage {
  frames: TranscriptFrame[];
  next_epoch?: string | null;
  next_sequence: number;
  has_more: boolean;
}
export interface CmuxViewOutcome {
  state: CmuxViewState;
  message: string;
  retry_available: boolean;
  surface?: CmuxSessionSurface;
  recorded_output?: TranscriptPage;
}
export interface CmuxKeyboardControlOutcome {
  state: "pending" | "control" | "view_only" | "blocked" | "retired";
  message: string;
  surface: CmuxSessionSurface;
}
/** One exact session epoch whose retained output is being read. */
export interface HistorySelection {
  session_id: string;
  transcript_epoch: string;
}
export interface HistoryRetention {
  first_retained_sequence: number | null;
  high_water_sequence: number;
  gap_count: number;
  complete: boolean;
}
/** The complete retained selection as the service exported it. */
export interface HistoryExportText extends HistorySelection {
  export_hash: string;
  high_water_sequence: number;
  retention: HistoryRetention;
  text: string;
}
export type HistoryPaneViewState =
  | "reserved"
  | "opened"
  | "unknown"
  | "failed"
  | "closed";
export interface HistoryPaneView extends HistorySelection {
  id: string;
  operation_id: string;
  role_generation_id: string | null;
  high_water_sequence: number;
  export_hash: string | null;
  service_boot_id: string;
  workspace_id: string | null;
  surface_id: string | null;
  state: HistoryPaneViewState;
  failure_reason: string | null;
  retry_allowed: boolean;
  created_at: string;
  updated_at: string;
}
export interface HistoryPaneOutcome {
  view: HistoryPaneView;
  message: string;
}
export type WorkflowFamily = "trip" | "single_agent";
export type SingleAgentStage =
  | "waiting_to_start"
  | "writing"
  | "result_submitted_waiting_for_stop"
  | "awaiting_selected_checks"
  | "awaiting_review"
  | "review_running"
  | "review_blocked"
  | "awaiting_human"
  | "accepted"
  | "probe_evidence_recorded"
  | "changes_requested"
  | "needs_action"
  | "blocked";
export interface AcceptanceEvidence {
  kind: "source" | "check" | "manual" | "not_run";
  detail: string;
}
export interface AcceptanceRow {
  criterion: string;
  status: "met" | "unmet";
  evidence: AcceptanceEvidence[];
}
export interface SingleAgentResult {
  id: string;
  state: string;
  summary: string;
  acceptance_rows: AcceptanceRow[];
  snapshot_id: string | null;
  candidate_hash: string | null;
  selected_check_revision: number;
  created_at: string;
}
export type SingleAgentAction =
  | "accept_result"
  | "request_rework"
  | "authorize_check"
  | "resume_run"
  | "cancel";
/** The writer's retained conversation and whether a person can resume it. */
export interface SingleAgentResume {
  session_id: string;
  transcript_epoch: string;
  resume_count: number;
  available: boolean;
  reason: string | null;
}
export interface SingleAgentGuidanceChange {
  path: string;
  base_revision: string;
  approved_sha256: string;
  /** Null when the candidate deleted the file or it is not a regular file. */
  candidate_sha256: string | null;
}
/** A selected check as a person authorizes it; decisions repeat both hashes. */
export interface SingleAgentCheck {
  check_id: string;
  check_key: string;
  original_text: string;
  command_kind: "exact_argv" | "exact_shell";
  executable: string | null;
  arguments: string[];
  shell_command: string | null;
  cwd: string;
  exact_command_hash: string;
  scope_hash: string;
  authorization: "authorized" | "denied" | "missing";
  latest_run_id: string | null;
  latest_run_status: string | null;
  latest_run_passed: boolean | null;
}
export interface SingleAgentRun {
  preset?: SingleAgentPreset;
  review?: {
    delivery_id: string; state: string; reason: string | null; ordinal: number;
    remaining_deliveries: number; repair_used: boolean; verdict: string | null;
    summary: string | null; findings: string[]; candidate_hash: string; result_binding_id: string;
  } | null;
  attempt_id: string;
  definition_id: string | null;
  definition_state: string;
  profile_revision_id: string | null;
  execution_config_revision_id: string | null;
  parent_attempt_id: string | null;
  /** Set when the task is the disposable probe of this profile admission. */
  probe_admission_id: string | null;
  stage: SingleAgentStage;
  /** Plain-language explanation of the stage and what happens next. */
  stage_reason: string;
  selected_check_ids: string[];
  /** Each selected check against the current candidate, once one exists. */
  checks: SingleAgentCheck[];
  /** Approved guidance the candidate changes; accepting repeats the hash. */
  guidance_changes: SingleAgentGuidanceChange[];
  guidance_change_hash: string | null;
  resume: SingleAgentResume | null;
  result: SingleAgentResult | null;
  available_actions: SingleAgentAction[];
  /** Acceptance never records Git integration; that stays separate. */
  integration_recorded: boolean;
}
export type WorkspaceMode = "isolated_worktree" | "main_checkout";
export type SingleAgentPreset = "single_agent" | "repository_research" | "build_and_review";
export type ProfilePurpose = "workspace_writer" | "repository_reader" | "repository_reviewer";
export interface TaskCheckoutScope {
  task_id: string;
  project_id: string;
  checkout_root: string;
  repository_identity: string;
  workspace_mode: WorkspaceMode;
  selection_revision: number;
  selection_hash: string;
  writer_policy_hash: string;
  configuration_hash: string;
  scope_hash: string;
}
export interface TaskWorkflow {
  preset?: SingleAgentPreset;
  reviewer_profile_revision_id?: string | null;
  family: WorkflowFamily;
  workspace_mode?: WorkspaceMode;
  checkout_scope?: TaskCheckoutScope | null;
  checkout_authorized?: boolean;
  checkout_authorization_reason?: string | null;
  definition_id: string | null;
  execution_config_revision_id: string | null;
  profile_revision_id: string | null;
  selected_profile_revision?: Pick<AgentProfileRevision, "id" | "provider" | "model" | "effort"> | null;
  check_ids: string[];
  selection_revision: number;
  admission_state: "draft" | "admitted" | "invalidated";
  admission_reason: string | null;
  run: SingleAgentRun | null;
}
export interface ExecutionConfiguration {
  id: string;
  revision: number;
  content_hash: string;
  configuration: Record<string, unknown>;
  checks: Array<Record<string, unknown>>;
  approved_at: string;
}
export interface AgentProfileRevision {
  purpose?: ProfilePurpose;
  id: string;
  revision: number;
  provider: Provider;
  model: string;
  effort: string;
  instructions_hash: string;
  policy_id: string;
  policy_hash: string;
  adapter_hash: string;
  authority: string;
  session_contract: string;
  profile_hash: string;
  created_at: string;
}
export interface AgentProfile {
  id: string;
  display_name: string;
  version: number;
  current_revision: AgentProfileRevision | null;
}
export interface ProfileAdmission {
  id: string;
  profile_revision_id: string;
  execution_config_revision_id: string;
  state: "pending" | "activated" | "invalidated";
  /** Why the profile cannot run yet, when it is not activated. */
  state_reason: string | null;
  /** The disposable task whose run proves this admission, once started. */
  probe_task_id: string | null;
  activated_at: string | null;
  updated_at: string;
  /**
   * Whether `probe_profile_admission` would start a native probe now, by the
   * command's own checks; the command still refuses on its own.
   */
  probe_available: boolean;
  /** Why no probe can start now; set exactly when `probe_available` is false. */
  probe_unavailable_reason: string | null;
}
export interface ProjectExecution {
  default_preset?: SingleAgentPreset;
  project_id: string;
  default_family: WorkflowFamily;
  default_version: number;
  configurations: ExecutionConfiguration[];
  profiles: AgentProfile[];
  admissions: ProfileAdmission[];
}
export interface ExecutionCheckInput {
  check_key: string;
  command_kind: "exact_argv" | "exact_shell";
  executable?: string | null;
  arguments?: string[];
  shell_command?: string | null;
  cwd: string;
  timeout_seconds: number;
  acceptance_rows?: string[];
  relevant_inputs?: string[];
  original_text: string;
}
export interface ExecutionConfigurationInput {
  guidance_paths: string[];
  testing_coverage: "minimal" | "moderate" | "extensive";
  documentation_policy: string;
  checks: ExecutionCheckInput[];
}
export interface AgentProfileInput {
  purpose?: ProfilePurpose;
  display_name: string;
  provider: Provider;
  model: string;
  effort: string;
  instructions_text: string;
}
export interface TaskWorkflowSelectionInput {
  preset?: SingleAgentPreset;
  reviewer_profile_revision_id?: string | null;
  family: WorkflowFamily;
  workspace_mode?: WorkspaceMode;
  execution_config_revision_id?: string | null;
  profile_revision_id?: string | null;
  check_ids?: string[];
}
export type WorkflowCommand =
  | {
    kind: "verify_main_checkout";
    operation_id: string;
    task_id: string;
    expected_version: number;
    role?: Role | null;
  }
  | {
    kind: "save_execution_configuration";
    operation_id: string;
    project_id: string;
    expected_revision: number;
    configuration: ExecutionConfigurationInput;
  }
  | {
    kind: "save_agent_profile";
    operation_id: string;
    project_id: string;
    profile_id?: string | null;
    expected_version?: number | null;
    profile: AgentProfileInput;
  }
  | {
    kind: "prepare_profile_admission";
    operation_id: string;
    project_id: string;
    profile_revision_id: string;
    execution_config_revision_id: string;
  }
  | {
    /** Queues a disposable probe run; refused while the contract is unqualified. */
    kind: "probe_profile_admission";
    operation_id: string;
    project_id: string;
    admission_id: string;
  }
  | {
    kind: "activate_profile_admission";
    operation_id: string;
    project_id: string;
    admission_id: string;
  }
  | {
    kind: "set_project_workflow_default";
    preset?: SingleAgentPreset;
    operation_id: string;
    project_id: string;
    expected_version: number;
    family: WorkflowFamily;
  }
  | {
    kind: "set_task_workflow";
    operation_id: string;
    task_id: string;
    expected_version: number;
    selection: TaskWorkflowSelectionInput;
  }
  | {
    kind: "accept_result";
    operation_id: string;
    task_id: string;
    attempt_id: string;
    expected_version: number;
    result_binding_id: string;
    candidate_hash: string;
    /** Required exactly when the run reports guidance changes. */
    guidance_change_hash?: string | null;
  }
  | {
    kind: "request_rework";
    operation_id: string;
    task_id: string;
    attempt_id: string;
    expected_version: number;
    result_binding_id: string;
    candidate_hash: string;
    feedback: string;
  }
  | {
    /** An omitted selection resolves the project default at creation. */
    kind: "create_task";
    operation_id: string;
    project_id: string;
    title: string;
    description: string;
    acceptance_criteria: string[];
    priority: number;
    selection?: TaskWorkflowSelectionInput | null;
    conversation_source?: ConversationSourceInput;
  }
  | {
    /** Bound to the session and transcript epoch the person reviewed. */
    kind: "resume_run";
    operation_id: string;
    task_id: string;
    attempt_id: string;
    expected_version: number;
    session_id: string;
    transcript_epoch: string;
    message?: string | null;
  }
  | {
    kind: "authorize_check";
    operation_id: string;
    task_id: string;
    attempt_id: string;
    check_id: string;
    exact_command_hash: string;
    scope_hash: string;
    decision: "authorized" | "denied";
    lifetime: "once" | "run";
  };
export interface WorkflowCommandResult {
  operation_id: string;
  entity_kind: string;
  entity_id: string;
  version: number | null;
  state: string;
  detail: Record<string, unknown>;
}
export type ValidationProvider = "codex" | "claude";
export interface GeminiQuotaWindow {
  window: "weekly" | "5h";
  remaining_fraction: number;
  reset_time?: string;
}
export type GeminiQuota =
  | { state: "unsupported" | "unchecked" | "unknown" }
  | { state: "failed"; checkedAt: string }
  | { state: "available"; checkedAt?: string; windows: GeminiQuotaWindow[] };
export type AgyInstallation =
  | { state: "unavailable" | "inspection_failed" }
  | {
    state: "installed";
    version: string;
    runtime: "managed_sign_in_blocked_in_qualification" | "interactive_role_tools_observed" | "interactive_candidate" | "unqualified";
    sign_in: "unchecked" | "cli_available" | "authentication_required" | "undetermined";
    quota: GeminiQuota;
  };
export interface ProviderValidationSelection {
  provider: ValidationProvider;
  model: string;
  effort: string;
}
export type ProviderCheckPlan = "reuse_proof" | "model_call" | "unavailable";
export interface CompatibilityUpdateStatus {
  sequence: number | null;
  updated_at: string | null;
  expires_at: string | null;
  last_checked_at: string | null;
  automatic: boolean;
  expired: boolean;
  problem: string | null;
  conversation_versions: string[];
}
/** What the service found locally for one provider; no model was contacted. */
export interface ProviderInstallation {
  provider: ValidationProvider;
  ready: boolean;
  executable_path: string | null;
  executable_version: string | null;
  account_identity: string | null;
  authentication: string | null;
  requires_cli_sign_in?: boolean | null;
  model_calls_disabled_reason: string | null;
  writer_unavailable_reason?: string | null;
  trip_unavailable_reason?: string | null;
  conversation_unavailable_reason?: string | null;
  trip_supported_versions?: string[];
  writer_supported_versions?: string[];
  trip_requires_worktree?: boolean | null;
  writer_requires_worktree?: boolean | null;
  guidance: string | null;
}
export interface ProviderCheckPreview {
  ordinal: number;
  provider: ValidationProvider;
  model: string;
  effort: string;
  plan: ProviderCheckPlan;
  reason: string;
  proof_observed_at: string | null;
  proof_expires_at: string | null;
  /** Advisory only; never decides whether a check runs. */
  model_listed: boolean | null;
  writer_profile_issue?: string | null;
  trip_profile_issue?: string | null;
}
export interface ProviderValidationPreview {
  preview_hash: string;
  installations: ProviderInstallation[];
  checks: ProviderCheckPreview[];
  model_calls_required: number;
}
export type ProviderCheckState =
  | "pending"
  | "reserved"
  | "running"
  | "succeeded"
  | "failed"
  | "delivery_unknown"
  | "cancel_requested"
  | "cancelled"
  | "skipped";
export interface ProviderCheck {
  id: string;
  ordinal: number;
  provider: ValidationProvider;
  model: string;
  effort: string;
  state: ProviderCheckState;
  reused_proof: boolean;
  reason: string | null;
  proof_observed_at: string | null;
  proof_expires_at: string | null;
  updated_at: string;
}
export interface ProviderValidationBatch {
  id: string;
  operation_id: string;
  state: "running" | "cancel_requested" | "finished" | "cancelled";
  model_calls_authorized: boolean;
  max_model_calls: number;
  created_at: string;
  updated_at: string;
  finished_at: string | null;
  checks: ProviderCheck[];
}
/**
 * The settled outcome of one exact start request: the batch it started, or
 * proof that it never started and never will. Settling contacts no model.
 */
export type ProviderValidationStartOutcome =
  | { outcome: "started"; batch: ProviderValidationBatch }
  | { outcome: "closed_without_start"; operation_id: string; closed_at: string };
/** App-wide evidence only; it never grants a project capability. */
export interface ProviderProof {
  provider: ValidationProvider;
  model: string;
  effort: string;
  executable_version: string | null;
  account_identity: string | null;
  observed_at: string;
  expires_at: string;
  expired: boolean;
}
export interface ProviderValidationState {
  batches: ProviderValidationBatch[];
  proofs: ProviderProof[];
}
export interface CheckRun {
  [key: string]: unknown;
  id: string;
  attempt_id: string;
  candidate_hash?: string | null;
  check_id?: string | null;
  selected_check_revision?: number | null;
  suite_name?: string | null;
  suite_version?: number | null;
  executable?: string | null;
  arguments?: string[] | null;
  status: string;
  launch_state?: string | null;
  launch_error?: string | null;
  exit_code?: number | null;
  inputs_hash?: string | null;
  acceptance_coverage: unknown[];
  elapsed_millis?: number | null;
  freshness_state: string;
  evidence: Record<string, unknown>;
  created_at: string;
  finished_at?: string | null;
}
export interface SwitchIntent {
  id: string;
  attempt_id: string;
  role: Role;
  lane_id: string;
  old_generation_id: string;
  new_generation_id?: string | null;
  requested_settings_revision: number;
  checkpoint_snapshot_id: string;
  handoff: Record<string, unknown>;
  state: string;
  updated_at: string;
}
export interface WorkflowControl {
  id: string;
  attempt_id: string;
  role_generation_id?: string | null;
  kind: string;
  state: string;
  payload: Record<string, unknown>;
  updated_at: string;
}
export type ContinuationActionKind =
  | "exact_resume"
  | "fresh_accounted_retry"
  | "replace_stale_authority"
  | "wait_for_exit"
  | "wait_for_capacity"
  | "wait_for_service"
  | "recover_ownership"
  | "retry_graceful_stop"
  | "force_stop_exact_process"
  | "prepare_corrected_runtime"
  | "authorize_implementation"
  | "migrate_attempt"
  | "authorize_additional_explorer"
  | "recover_setup_apply"
  | "recover_workspace_reservation"
  | "continue_fresh_dispatch"
  | "start_managed_legacy_attempt"
  | "refresh_and_reconcile"
  | "authorization_required"
  | "recover_failed_step"
  | "terminal_incomplete";
export interface ContinuationAction {
  kind: ContinuationActionKind;
  enabled: boolean;
  reason: string;
  owner: "service" | "human" | "provider" | "external" | string;
  waiting_for?: string | null;
  since?: string | null;
  deadline_at?: string | null;
  operation: string;
  binding: Record<string, unknown>;
  accounting_note?: string | null;
}
/** `recovery[].detail` of a failed automatic step; its record has no session. */
export interface FailedStepDetail {
  kind: "coordinator_failure";
  task_id: string;
  operation: string;
  causal_identity: unknown;
  effect_certainty: "none" | "possible";
  cause: string;
  failure_key: string;
}
export interface ProductionRoleRestriction {
  provider: Provider;
  role: Role;
  status: "unverified" | "limited" | "unsupported";
  reason: string;
}
export interface CapabilityEvidence {
  id?: string;
  rowid?: number;
  provider: Provider;
  version?: string;
  role: Role;
  mode: string;
  config_hash?: string;
  hook_hash?: string;
  status: "unverified" | "supported" | "limited" | "unsupported";
  proof?: Record<string, unknown>;
  gaps: string[];
  checked_at?: string;
  compatibility?: CompatibilityExplanation | null;
}
export type FunctionalObservation =
  | {
    status: "passed";
    binding_hash: string;
    challenge: string;
    session_mode: "fresh" | "retained";
  }
  | {
    status: "failed";
    failure_category:
      | "os_denial"
      | "provider_denial"
      | "shell_construction"
      | "model_refusal"
      | "observation_unavailable"
      | "unexpected_result"
      | "authentication_missing";
  }
  | { status: "missing_context" };
export interface FunctionalCapabilityProofInput {
  qualification_contract: "functional-v2";
  operation_id: string;
  session_id: string;
  evidence_reference: string;
  main?: {
    observation_request_hash: string;
    native_command: string;
    native_session_id: string;
    role_generation_id: string;
    observation: FunctionalObservation;
  } | null;
}
export interface CapabilityRecordFunctionalProofOperation {
  kind: "capability_record_functional_proof";
  proof: FunctionalCapabilityProofInput;
}
export type CompatibilityStatus =
  | "matched"
  | "unknown_version"
  | "ambiguous_manifest"
  | "contract_changed"
  | "evidence_stale"
  | "manifest_invalid";
export type CompatibilitySafeAction =
  | "install_supported_provider_version"
  | "update_llmrelay_release"
  | "requalify_exact_profile"
  | "inspect_local_provider_configuration"
  | "contact_operator";
export interface CompatibilityExplanation {
  status: CompatibilityStatus;
  observed_version: string | null;
  pack_id: string | null;
  pack_revision: string | null;
  contract_id: string | null;
  contract_revision: string | null;
  short_hash: string | null;
  predicate_id: string | null;
  missing_evidence: string[];
  action: CompatibilitySafeAction;
  message: string;
}
export interface RolePreparation {
  task_id: string;
  role: Role;
  requested_revision: number;
  config: RoleConfig;
  capability_key?: string;
  qualification_contract?: unknown;
  generic_capability_supported?: boolean;
  exact_runtime_authority?: boolean;
  exact_runtime_reason?: string;
  task_profile_activated?: boolean;
  task_profile_reason?: string;
  task_profile_source?: "project_default" | "task_override";
  adapter?: string;
  runtime_admission?: RuntimeAdmissionState | null;
  status: "unverified" | "supported" | "unsupported";
  reason: string;
  compatibility?: CompatibilityExplanation | null;
}
export type AttentionCategory =
  | "permission"
  | "decision"
  | "recovery"
  | "compatibility"
  | "blocked"
  | "awaiting_acceptance";
export interface TaskAttentionTarget {
  project_id: string;
  task_id: string;
  task_version: number;
}
export type ConversationAttentionTarget = { kind: "conversation"; project_id: string; conversation_id: string; generation: string; request_id: string | null; turn_id: string | null; operation_id: string | null };
export type AttentionTarget =
  | ConversationAttentionTarget
  | ({ kind: "task" } & TaskAttentionTarget)
  | {
    kind: "attempt";
    project_id: string;
    task_id: string;
    attempt_id: string;
    phase: string;
    plan_hash: string | null;
    candidate_hash: string | null;
  }
  | {
    kind: "session";
    project_id: string;
    task_id: string;
    attempt_id: string;
    session_id: string;
    role_generation_id: string;
  }
  | {
    kind: "permission_request";
    project_id: string;
    task_id: string;
    attempt_id: string;
    session_id: string;
    request_id: string;
    request_revision: number;
  }
  | {
    kind: "recovery_record";
    project_id: string;
    task_id: string;
    attempt_id: string;
    recovery_id: string;
  }
  | {
    kind: "project_setup";
    project_id: string;
    setup_operation_id: string | null;
  }
  | {
    kind: "role_settings";
    project_id: string;
    task_id: string;
    role: Role;
    settings_revision: number;
  }
  | { kind: "diagnostics" };
export type AttentionActionKind =
  | "open_task"
  | "review_plan"
  | "review_request"
  | "review_result"
  | "answer_question"
  | "open_agent_output"
  | "open_project_setup"
  | "open_agent_settings"
  | "open_diagnostics"
  | "resolve_issue";
export interface AttentionItem {
  id: string;
  category: AttentionCategory;
  title: string;
  reason: string;
  task_title?: string | null;
  role?: Role | null;
  /** Label for the item's button; routing uses only `target`. */
  action?: { kind: AttentionActionKind; label: string } | null;
  target: AttentionTarget | null;
  held_tasks: TaskAttentionTarget[];
  /** Raw diagnostic text, shown only under Technical details. */
  details?: string | null;
}

export interface DesktopActivation {
  instance_key: string;
  attention_id: string;
  episode_key: string;
}

export type DesktopTarget =
  | { outcome: "current"; attention_id: string; target: AttentionTarget; revision: string; incarnation: string }
  | { outcome: "stale"; message: string };
/** Where an unfinished task stands, from authoritative workflow evidence. */
export interface TaskProgress {
  reason_code: string;
  waiting_reason: string;
  responsible: "you" | "llmrelay" | "agent" | "external";
  responsible_role: Role | null;
  next_operation: string | null;
  next_target: AttentionTarget | null;
  waiting_since: string | null;
  last_meaningful_at: string | null;
  last_meaningful_event: string | null;
  last_agent_activity_at: string | null;
  activity: "no_live_agent" | "agent_live_idle" | "agent_active_without_progress";
}
/**
 * What a changed instruction file is compared with. `pinned` bytes hash to the
 * file's `previous_sha256`; `base_commit` bytes are only the workspace's base
 * commit version and are never the reviewed pin; `unavailable` explains why
 * no comparison is offered.
 */
export interface GuidancePreviewBaseline {
  source: "pinned" | "base_commit" | "unavailable";
  revision: string;
  sha256: string | null;
  reason: string | null;
}
/** Lines keep their newline; long unchanged runs collapse to a count. */
export type GuidanceDiffLine =
  | { kind: "context" | "removed" | "added"; text: string }
  | { kind: "unchanged"; lines: number };
export interface GuidancePreviewFile {
  path: string;
  previous_sha256: string;
  sha256: string;
  /** The complete current content whose hash is `sha256`. */
  content: string;
  /** Absent from older services, which offer no comparison. */
  baseline?: GuidancePreviewBaseline;
  /** Present exactly when the baseline is not `unavailable`. */
  diff?: GuidanceDiffLine[] | null;
}
export interface GuidanceReauthorizationPreview {
  task_id: string;
  attempt_id: string;
  expected_version: number;
  plan_hash: string;
  config_revision_id: string;
  policy_hash: string;
  /** The worktree the files were read from; absent from older services. */
  workspace?: { path: string; base_revision: string };
  files: GuidancePreviewFile[];
}
/**
 * The next step a task offers on its board card and in its header: the first
 * of the task's attention items, which is the one `item_id` opens.
 */
export interface TaskAction {
  task_id: string;
  item_id: string;
  action: { kind: AttentionActionKind; label: string };
  /** Every attention item naming this task, in precedence order. */
  item_ids: string[];
}
export interface TaskContentRecord {
  kind: "report" | "rework_request";
  id: string;
  created_at: string;
  role?: ExecutionActor;
  outcome?: string;
  summary: string;
  plan?: string | null;
  review_kind?: string | null;
  superseded_by_native_turn?: { hook_event_id: string; superseded_at: string } | null;
}
export type CurrentInputKind = "question" | "blocked";
export type CurrentInputUnavailableReason =
  | "not_recorded"
  | "missing"
  | "mismatched"
  | "superseded"
  | "generation_replaced";
interface CurrentInputSourceBinding {
  attempt_id: string;
  kind: CurrentInputKind;
  /** The reporting generation's actor, when it belongs to this attempt. */
  role: ExecutionActor | null;
  result_id: string | null;
  role_generation_id: string | null;
}
/**
 * The exact report behind the current attempt's input hold. It is context
 * only: it names no reply target and grants no approval or resume. An
 * unavailable source must not be replaced by any other record.
 */
export type CurrentInputSource =
  | (CurrentInputSourceBinding & {
    state: "available";
    /** Never carries plan text; plans open in the plan viewer. */
    report: TaskContentRecord;
  })
  | (CurrentInputSourceBinding & {
    state: "unavailable";
    unavailable_reason: CurrentInputUnavailableReason;
  });
export interface TaskContent {
  task_id: string;
  attempt_id: string | null;
  content_revision: string;
  records: TaskContentRecord[];
  truncated: boolean;
  /**
   * Null when no agent report holds the current attempt for input. Absent
   * from older services, which cannot identify the hold's report.
   */
  current_input?: CurrentInputSource | null;
}
/** Revisions are opaque canonical decimals, comparable only within one incarnation. */
export interface StateCursor {
  incarnation: string;
  revision: string;
}
export type StateWaitResult =
  | (StateCursor & { outcome: "state_changed" | "reset"; state: AppState })
  | (StateCursor & { outcome: "unchanged" });
export interface AppState extends StateCursor {
  schema: number;
  generated_at: string;
  projects: Project[];
  tasks: Task[];
  profile_sets: ProfileSet[];
  task_recipes: TaskRecipe[];
  recipe_schedules: RecipeSchedule[];
  production_role_restrictions: ProductionRoleRestriction[];
  capabilities: CapabilityEvidence[];
  active_sessions: Session[];
  controls: WorkflowControl[];
  guidance: Array<Record<string, unknown>>;
  check_suites: Array<Record<string, unknown>>;
  checks: CheckRun[];
  switches: SwitchIntent[];
  recovery: Array<Record<string, unknown>>;
  history: Array<Record<string, unknown>>;
  instance_settings: {
    version: number;
    auto_resume_eligible: boolean;
    updated_at: string;
  };
  restart_candidates: Array<{
    session_id: string;
    attempt_id: string;
    task_id: string;
    source: string;
    state: string;
    reason: string;
    requested_by?: string;
    result: Record<string, unknown>;
    updated_at: string;
  }>;
  permission_requests: PermissionRequest[];
  permission_rules: PermissionRule[];
  trip_setups?: TripSetupState[];
  trip_explorer?: TripExplorerState[];
  trip_lanes?: TripLaneState[];
  trip_checks?: TripVerificationCheck[];
  trip_task_verification?: TripTaskVerification[];
  continuation_actions: ContinuationAction[];
  decisions: DecisionExplanation[];
  attention: AttentionItem[];
  /** Absent from older services; derived from `attention` by the host. */
  task_actions?: TaskAction[];
  /** Absent from older services; app-wide and outside every project. */
  provider_validation?: ProviderValidationState;
  /** Absent from older services; per-project Single agent setup. */
  workflow_execution?: ProjectExecution[];
  resources: {
    active_sessions: number;
    active_controls: number;
    queued_guidance: number;
    running_checks: number;
    observed_at: string;
    capacity?: {
      global_processes: number;
      active_invocations_per_provider: number;
      managers_per_provider: number;
      idle_persistent_managers_count_as_invocations: boolean;
      occupied_global: number;
      occupied_by_provider: { codex: number; claude: number };
      occupied_managers: number;
      occupied_managers_by_provider: { codex: number; claude: number };
      issued_reservations: number;
      policy: string;
    };
    processes: Array<Record<string, unknown>>;
  };
}

export type DecisionEvidenceState =
  | "satisfied"
  | "missing"
  | "stale"
  | "pending"
  | "uncertain"
  | "unknown";
export type DecisionOwner = "service" | "human" | "provider" | "external";
export interface DecisionPrerequisite {
  code: string;
  state: DecisionEvidenceState;
  owner: DecisionOwner;
  evidence: unknown;
  message?: string;
}
export interface DecisionBinding {
  project_id?: string;
  task_id?: string;
  attempt_id?: string;
  session_id?: string;
  role_generation_id?: string;
  recovery_id?: string;
  expected_task_version?: number;
  expected_project_version?: number;
  expected_instance_version?: number;
  candidate_state?: string;
}
export interface DecisionExplanation {
  decision_schema: 1;
  reason_code: string;
  disposition: "ready" | "waiting" | "held" | "retry_deferred" | "terminal";
  subject: DecisionBinding;
  observed_revision: Record<string, unknown>;
  primary_blocker?: DecisionPrerequisite | null;
  prerequisites: DecisionPrerequisite[];
  ownership: { owner: DecisionOwner; state: string; binding: DecisionBinding };
  next_action?: {
    operation: string;
    enabled: boolean;
    owner: DecisionOwner;
    binding: DecisionBinding;
    accounting_note?: string;
  } | null;
  control_policy: { allowed_controls: string[]; disabled_reason_code?: string };
}
export interface RestartPreview {
  decision_schema: 1;
  snapshot: {
    captured_at: string;
    process_inventory: DecisionEvidenceState;
    boot_identity: DecisionEvidenceState;
    dispatch_enabled: boolean;
    draining: boolean;
    revalidation_required: boolean;
    notice: string;
  };
  sessions: Array<{
    classification:
      | "resumable"
      | "fresh_only"
      | "blocked"
      | "uncertain"
      | "awaiting_approval"
      | "complete";
    can_resume_now: boolean;
    could_resume_after_confirmed_shutdown: boolean;
    decision: DecisionExplanation;
  }>;
}
export interface RestartResumeResult {
  operation_id?: string | null;
  mode: "selected" | "eligible";
  state: "admitting" | "resumed" | "queued" | "completed";
  selected_ids: string[];
  queued_ids: string[];
  omitted_ids: string[];
  omitted_count: number;
  outcomes: Array<
    { session_id: string; state: string; reason?: string; next_due_at?: string }
  >;
}
export interface PermissionNativeResolution {
  kind: "tool_finished" | "tool_failed" | "native_denied";
  hook_event_id: string;
  tool_use_id: string;
  observed_at: string;
}
export interface PermissionRequest {
  id: string;
  project_id: string;
  task_id: string;
  attempt_id: string;
  session_id: string;
  role_generation_id: string;
  /** Null for a Single agent request, which is no TRIP role. */
  role: Role | null;
  /** Absent from older services. */
  actor?: ExecutionActor;
  provider: Provider;
  native_session_id: string;
  tool_name: string;
  input: unknown;
  requested_access: unknown;
  reason?: string;
  command_display?: string;
  family_preview?: {
    session?: PermissionScopePreview;
    project?: PermissionScopePreview;
  };
  family_unavailable_reason?: string;
  created_at: string;
  deadline_at: string;
  state: string;
  actionable: boolean;
  native_correlation_available: boolean;
  native_resolution: PermissionNativeResolution | null;
  revision: number;
  decision_kind?: string;
  decision_actor?: string;
  decision_reason?: string;
  decided_at?: string;
  matching_rule_id?: string;
  delivery_state: string;
  delivery_reserved_at?: string;
  reserved_behavior?: string;
  delivered_at?: string;
  delivery_unknown_at?: string;
  delivery_reason?: string;
  consumed_at?: string;
}
export interface PermissionScopePreview {
  lifetime: "session" | "project";
  command_family: string;
  arguments: string;
  provider: Provider;
  role: ExecutionActor;
  native_session?: string;
  worktree?: string;
  registered_root?: string;
  coverage: string;
  warning: string;
  configuration_binding: string;
}
export interface PermissionRule {
  id: string;
  provider: Provider;
  project_id: string;
  /** Null for a Single agent rule, which is no TRIP role. */
  role: Role | null;
  /** Absent from older services. */
  actor?: ExecutionActor;
  lifetime: "session" | "project";
  session_id?: string;
  display_family: string;
  scope: Record<string, unknown>;
  created_at: string;
  revoked_at?: string;
  last_used_at?: string;
  use_count: number;
  revision: number;
}
export type TripHumanAction =
  | { action: "inspect_project"; project_id: string }
  | {
    action: "begin_setup";
    project_id: string;
    expected_project_version: number;
    host_manager: RoleConfig;
  }
  | {
    action: "save_setup_draft";
    setup_operation_id: string;
    expected_project_version: number;
    proposal: Record<string, unknown>;
  }
  | {
    action: "revise_setup_draft";
    setup_operation_id: string;
    expected_project_version: number;
    proposal: Record<string, unknown>;
  }
  | {
    action: "stop_setup_manager";
    setup_operation_id: string;
    expected_project_version: number;
  }
  | {
    action: "change_setup_manager";
    setup_operation_id: string;
    expected_project_version: number;
    host_manager: RoleConfig;
  }
  | {
    action: "authorize_setup_probes";
    setup_operation_id: string;
    proposal_hash: string;
  }
  | {
    action: "prepare_runtime_admission";
    project_id: string;
    task_id?: string;
    role?: Role;
    settings_revision?: number;
    cmux_socket_path?: string;
    expected_version: number;
  }
  | {
    action: "authorize_runtime_admission";
    admission_id: string;
    scope_hash: string;
  }
  | {
    action: "publish_runtime_proof";
    admission_id: string;
    role: Role;
  }
  | {
    action: "finalize_installation";
    setup_operation_id: string;
    proposal_hash: string;
  }
  | {
    action: "authorize_installation";
    setup_operation_id: string;
    proposal_hash: string;
    approved_preimages_hash: string;
    final_source_set_hash: string;
  }
  | {
    action: "apply_installation";
    setup_operation_id: string;
    proposal_hash: string;
  }
  | { action: "recover_installation"; setup_operation_id: string }
  | {
    action: "adopt_installation";
    project_id: string;
    expected_project_version: number;
    configuration: Record<string, unknown>;
  }
  | {
    action: "migrate_attempt";
    task_id: string;
    attempt_id: string;
    expected_task_version: number;
    reviewed_plan_hash: string;
    config_revision_id: string;
  }
  | {
    action: "authorize_check";
    attempt_id: string;
    check_id: string;
    selected_revision: number;
    exact_command_hash: string;
    scope_hash: string;
    decision?: "approved" | "denied";
    lifetime: string;
  }
  | {
    action: "revoke_check_permission_rule";
    rule_id: string;
    expected_revision: number;
  }
  | {
    action: "extend_review_budget";
    task_id: string;
    attempt_id: string;
    expected_task_version: number;
    review_kind: "plan" | "code";
    additional: number;
  }
  | {
    action: "authorize_implementation";
    task_id: string;
    attempt_id: string;
    expected_task_version: number;
    plan_hash: string;
  }
  | {
    action: "authorize_additional_explorer";
    task_id: string;
    attempt_id: string;
    expected_task_version: number;
    stage: "rescue";
    justification: string;
  };
export type TripCommand =
  & { kind: "trip"; operation_id: string }
  & TripHumanAction;
export type TripOperation =
  | {
    kind: "trip_setup_dispatch";
    operation_id: string;
    attempt_id: string;
    role: Role;
    fresh_resume_rejection?: Record<string, unknown>;
  }
  | {
    kind: "runtime_probe_launch";
    operation_id: string;
    admission_id: string;
    role: Role;
  }
  | {
    kind: "runtime_probe_resume";
    operation_id: string;
    admission_id: string;
    role: Role;
  }
  | {
    kind: "role_dispatch";
    attempt_id: string;
    role: Role;
    lane?: string;
    prompt: string;
  }
  | {
    kind: "check_run";
    operation_id: string;
    attempt_id: string;
    check_id: string;
    suite_name?: never;
  };
export type Command = Record<string, unknown> & {
  kind: string;
  operation_id: string;
};
export type Operation = Record<string, unknown> & { kind: string };
export interface ConversationProfile {
  id: string;
  project_id: string;
  execution_config_revision_id: string;
  model: string;
  effort: string;
  instructions: string;
  instructions_hash: string;
  profile_hash: string;
}
export interface ConversationAdmission {
  id: string;
  profile_revision_id: string;
  recorded_state: string;
  evidence_hash: string | null;
  probe_invocation_id: string | null;
  live_eligibility_checked: boolean;
}
export interface ConversationSummary {
  id: string;
  project_id: string;
  admission_id: string;
  state: string;
  generation: string;
  session_id: string | null;
  reservation_state: string | null;
  active_turn_id: string | null;
  binding_valid: boolean;
  is_probe: boolean;
  created_at: string;
  updated_at: string;
}
export interface ConversationPage<T> { items: T[]; next_cursor: string | null }
export interface ConversationEvent {
  sequence: number;
  kind: string;
  payload: Record<string, unknown>;
  turn_id: string | null;
  operation_id: string | null;
  observed_at: string;
}
export interface ConversationDetail {
  conversation: ConversationSummary;
  profile: ConversationProfile;
  admission: ConversationAdmission;
  unresolved_operation: boolean;
  unresolved_operation_id: string | null;
  requests: Array<{ generation: string; thread_id: string; turn_id: string; request_id: string; method: string; state: string }>;
  events: ConversationEvent[];
  next_after: number;
  has_more: boolean;
  history_coverage: string;
}
export type ConversationMessageSource =
  | { kind: "assistant"; conversation_id: string; turn_id: string | null; item_id: string | null }
  | { kind: "user"; conversation_id: string; operation_id: string };
export interface ConversationMessage {
  id: string;
  source: ConversationMessageSource;
  first_sequence: number;
  last_sequence: number;
  text: string;
  content_hash: string;
  selectable: boolean;
  coverage: string;
}
export interface ConversationSourceInput {
  conversation_id: string;
  messages: Array<{ message_id: string; content_hash: string }>;
}
export interface ConversationPromotion {
  project_id: string;
  source: ConversationSourceInput;
  previews: ConversationMessage[];
  original_request: string;
}
export interface TaskSources {
  project_id: string;
  task_id: string;
  conversation_source: null | {
    bundle_hash: string;
    bundle: {
      format_revision: number; project_id: string; conversation_id: string;
      attribution: { identity_hash: string; profile_revision_id: string; profile_hash: string; model: string; effort: string; executable_version: string; adapter_revision: string; adapter_hash: string; schema_hash: string };
      through_sequence: number; history_coverage: string;
      messages: Array<Omit<ConversationMessage, "selectable">>;
    };
  };
}
export interface ConversationMessages {
  messages: ConversationMessage[];
  through_sequence: number;
  history_coverage: string;
}
export type ConversationMutation =
  | { action: "with_knowledge"; operation_id: string; operation: KnowledgeConversationOperation; project_id: string; expected_consumer_version: number; selection: KnowledgeSelection[]; preview_fingerprint: string }
  | { action: "create_profile"; input: { operation_id: string; project_id: string; execution_config_revision_id: string; model: string; effort: string; instructions: string } }
  | { action: "prepare"; operation_id: string; profile_revision_id: string }
  | { action: "probe"; operation_id: string; admission_id: string }
  | { action: "activate"; operation_id: string; admission_id: string; evidence_hash: string }
  | { action: "start"; operation_id: string; admission_id: string; input: string }
  | { action: "submit"; operation_id: string; conversation_id: string; input: string }
  | { action: "steer"; operation_id: string; conversation_id: string; expected_turn_id: string; input: string }
  | { action: "interrupt_turn"; operation_id: string; conversation_id: string; expected_session_id: string; expected_generation: string; expected_turn_id: string }
  | { action: "disconnect_idle"; operation_id: string; conversation_id: string; expected_session_id: string; expected_generation: string }
  | { action: "resume" | "reconcile"; operation_id: string; conversation_id: string };
export interface ConversationWorkspaceIdentity {
  project_id: string;
  storage_scope: string;
}
export type ConversationRead =
  | { action: "workspace_identity"; project_id: string }
  | { action: "list" | "profiles" | "admissions"; project_id: string; cursor: string | null }
  | { action: "detail"; project_id: string; conversation_id: string; after: number }
  | { action: "task_sources"; project_id: string; task_id: string }
  | { action: "messages"; project_id: string; conversation_id: string }
  | { action: "receipt"; project_id: string; operation_id: string; original_request: ConversationMutation; request_hash: string };
export interface ConversationMutationResult {
  knowledge_manifest_id?: string;
  state?: string;
  conversation_id?: string;
  admission_id?: string;
  profile?: ConversationProfile;
}
export interface ConversationReceipt {
  operation_id: string;
  request_hash: string;
  found: boolean;
  kind: string | null;
  delivery_state: string | null;
  conversation_id: string | null;
  generation: string | null;
  profile_revision_id: string | null;
  admission_id: string | null;
  state: string | null;
  quiescence: string | null;
  retained_uncertainty_session_id?: string | null;
}
export const ROLES: Role[] = [
  "manager",
  "explorer",
  "plan_reviewer",
  "implementer",
  "code_reviewer",
  "final_verifier",
];
/** A permission DTO's null role is the Single agent, the only other actor. */
export const roleLabel = (role: ExecutionActor | null) =>
  role === null || role === "single_agent"
    ? "Single agent"
    : role.split("_").map((part) => part[0].toUpperCase() + part.slice(1))
      .join(" ");

export function qualificationContractLabel(contract: unknown): string {
  if (contract === undefined) return "Legacy denial diagnostic";
  if (contract === "functional-v2") return "Functional qualification";
  return "Unknown qualification contract";
}

export interface PermissionCoveragePreview {
  status: string;
  reason_code: string;
  explanation: string;
  family_compatible: boolean;
  recorded_state: string;
  saved_rules: Array<
    {
      rule_id: string;
      reason_code: string;
      explanation: string;
      eligible: boolean;
    }
  >;
}

export interface TaskActivityPage {
  events: Array<Record<string, unknown>>;
  next_cursor: string | null;
  historical_associations_incomplete: boolean;
}

export type HistorySourceKind = "task" | "comment" | "report" | "review" | "explorer_decision" | "result_acceptance" | "rework";
export interface HistoricalSourceKey {
  task_id: string;
  attempt_id: string | null;
  kind: HistorySourceKind;
  id: string;
}
export interface HistorySearchHit {
  source: HistoricalSourceKey;
  project_id: string;
  project_name: string;
  task_title: string;
  created_at: string;
  snippet: string;
  archived: boolean;
}
export interface HistorySearchFilters {
  query: string;
  project_id?: string;
  kind?: HistorySourceKind;
  exclude_archived: boolean;
}
export interface HistorySearchPage {
  results: HistorySearchHit[];
  next_cursor: string | null;
}
export interface HistoricalSource {
  hit: HistorySearchHit;
  text: string;
  truncated: boolean;
}
export type UsageGroupBy = "project" | "workflow" | "role";
export interface UsageComparisonFilters {
  group_by: UsageGroupBy;
  project_id?: string;
  workflow?: string;
  role?: string;
  start_date?: string;
  end_date?: string;
}
export interface UsageComparisonGroup {
  key: string;
  label: string;
  sessions: number;
  codex_sessions: number;
  claude_sessions: number;
  unknown_provider_sessions: number;
  sessions_with_observations: number;
  sessions_without_observations: number;
  usage: ObservedUsage;
}
export interface UsageComparisonPage {
  groups: UsageComparisonGroup[];
  next_cursor: string | null;
}


export type ComparisonCohort = "task" | "run";

export type ComparisonDimension = "project" | "workflow" | "preset" | "provider" | "model" | "effort" | "profile_revision" | "adapter";

export interface WorkflowComparisonQuery {
  cohort: ComparisonCohort;
  group_by: ComparisonDimension;
  project_id?: string | null;
  workflow?: string | null;
  preset?: string | null;
  provider?: string | null;
  model?: string | null;
  effort?: string | null;
  profile_revision?: string | null;
  adapter_id?: string | null;
  adapter_hash?: string | null;
  start_date?: string | null;
  end_date?: string | null;
  cursor?: string | null;
}

export type ComparisonAttributionState = "known" | "mixed" | "incomplete" | "unavailable";

export interface ComparisonAttribution {
  state: ComparisonAttributionState;
  values: string[];
}

export interface ComparisonExecutionIdentity {
  provider: string | null;
  model: string | null;
  effort: string | null;
  profile_revision: string | null;
  profile_hash: string | null;
  settings_revision: number | null;
  adapter_id: string | null;
  adapter_hash: string | null;
  executable_version: string | null;
  compatibility_revision: string | null;
}

export interface ComparisonDurationSummary {
  sum_millis: number | null;
  mean_millis: number | null;
  complete_samples: number;
  unavailable_samples: number;
  ongoing_samples: number;
}

export interface ComparisonCounts {
  units: number;
  accepted: number;
  cancelled: number;
  failed: number;
  incomplete: number;
  human_changes: number;
  provider_verdicts: number;
  provider_negative_verdicts: number;
  repairs_authorized: number;
  repairs_started: number;
  repair_classification_unavailable: number;
  human_classification_unavailable: number;
  provider_classification_unavailable: number;
  infrastructure_recoveries: number;
  complete_execution_epochs: number;
  missing_execution_epochs: number;
  ongoing_execution_epochs: number;
  never_executed_epochs: number;
  selected_checks: number;
  unknown_check_matrices: number;
  checks_passed: number;
  checks_failed: number;
  checks_running: number;
  checks_not_run: number;
  checks_stale: number;
  checks_unavailable: number;
  matching_sessions: number;
  sessions_with_usage: number;
  sessions_without_usage: number;
}

export interface WorkflowComparisonGroup {
  key: string;
  attribution: ComparisonAttribution;
  counts: ComparisonCounts;
  elapsed_to_acceptance: ComparisonDurationSummary;
  observed_execution_intervals: ComparisonDurationSummary;
  known_partial_execution_intervals: ComparisonDurationSummary;
  recorded_recovery_waits: ComparisonDurationSummary;
  check_execution: ComparisonDurationSummary;
  usage: ObservedUsage;
}

export interface WorkflowComparisonPage {
  groups: WorkflowComparisonGroup[];
  selection: WorkflowComparisonQuery;
  total_selected_units: number;
  displayed_group_units: number;
  cohort: ComparisonCohort;
  date_basis: string;
  outcome_scope: string;
  usage_scope: string;
  timing_scope: string;
  wait_scope: string;
  snapshot: string;
  next_cursor: string | null;
}

export type ComparisonEvidenceMetric = "all" | "outcome" | "execution" | "usage" | "human_change" | "provider_verdict" | "repair" | "recovery" | "check" | "timing";

export interface ComparisonEvidenceQuery {
  selection: string;
  snapshot: string;
  group: string;
  metric: ComparisonEvidenceMetric;
  cursor?: string | null;
}

export type ComparisonCheckState = "passed" | "failed" | "running" | "not_run" | "stale" | "unavailable";

export type ComparisonEvidenceFact =
  | {
    kind: "outcome";
    lifecycle: string;
    run_status: string | null;
    archived: boolean;
    human_acceptance_at: string | null;
    outcome: string;
  }
  | {
    kind: "execution";
    role_generation_id: string;
    session_id: string;
    transcript_epoch: string;
    identity: ComparisonExecutionIdentity;
    matching: boolean;
    usage: ObservedUsage;
  }
  | {
    kind: "usage_observation";
    provider: string;
    native_thread_id: string;
    native_turn_id: string;
    response_id: string;
    session_id: string;
    transcript_epoch: string;
    role_generation_id: string;
    accepted_hook_event_id: string;
    invalid: boolean;
    received_at: string;
    counters: ObservedUsageCounters;
    owner_task_id: string;
    owner_attempt_id: string;
    source_version: string;
    contract_revision: string;
  }
  | {
    kind: "classification_unavailable";
    metric: ComparisonEvidenceMetric;
    reason: string;
  }
  | {
    kind: "human_change";
    decision_id: string;
    child_attempt_id: string | null;
  }
  | {
    kind: "provider_verdict";
    decision_id: string;
    result_id: string | null;
    verdict: string;
  }
  | {
    kind: "repair";
    authorization_id: string;
    originating_decision_id: string;
    started_session_id: string | null;
    classification_reason: string | null;
  }
  | {
    kind: "recovery";
    recovery_id: string;
    session_id: string | null;
    state: string;
    reason: string | null;
    created_at: string;
    resolved_at: string | null;
    elapsed_millis: number | null;
    ongoing: boolean;
  }
  | {
    kind: "check";
    check_id: string;
    selection_revision: number;
    receipt_id: string | null;
    state: ComparisonCheckState;
    candidate_hash: string | null;
    inputs_hash: string | null;
    elapsed_millis: number | null;
    selected: boolean;
    reason: string | null;
    recorded_status: string | null;
    freshness_state: string | null;
    launch_state: string | null;
    exit_code: number | null;
  }
  | {
    kind: "unknown_check_matrix";
    reason: string;
  }
  | {
    kind: "timing";
    invocation: ComparisonInvocationTiming;
  }
  | {
    kind: "run";
    status: string;
    workflow: string | null;
    preset: string | null;
    created_at: string;
    human_acceptance_at: string | null;
    candidate_hash: string | null;
    selection_revision: number;
  }
  | {
    kind: "boundary";
    boundary_id: string;
    session_id: string;
    transcript_epoch: string;
    process_identity_hash: string;
    boundary_kind: string;
    observed_at: string;
  }
  | {
    kind: "boundary_conflict";
    boundary_id: string;
    fact_hash: string;
    observed_at: string;
  }
  | {
    kind: "task_timing";
    state: ComparisonTimingState;
    elapsed_millis: number | null;
    first_start_coverage_complete: boolean;
    reason: string | null;
  };

export interface ComparisonRecipeAttribution {
  recipe_revision_id: string;
  recipe_title: string;
  schedule_id: string | null;
  scheduled_for_utc: string | null;
  occurrence_id: string | null;
  authorization_id: string | null;
  root_attempt_id: string | null;
  occurrence_outcome: string | null;
  occurrence_reason: string | null;
}

export interface ComparisonEvidenceRow {
  key: string;
  unit_id: string;
  task_id: string;
  attempt_id: string | null;
  recipe_attribution?: ComparisonRecipeAttribution | null;
  source: HistoricalSourceKey | null;
  fact: ComparisonEvidenceFact;
  truncated: boolean;
}

export interface ComparisonEvidencePage {
  rows: ComparisonEvidenceRow[];
  total_rows: number;
  snapshot: string;
  next_cursor: string | null;
}

export type ComparisonTimingState = "complete" | "ongoing" | "unavailable" | "never_executed";

export interface ComparisonInvocationTiming {
  evidence_basis: string | null;
  session_id: string;
  role_generation_id: string;
  transcript_epoch: string | null;
  process_identity_hash: string | null;
  start_boundary_id: string | null;
  end_boundary_id: string | null;
  observed_start: string | null;
  observed_end: string | null;
  elapsed_millis: number | null;
  state: ComparisonTimingState;
  unavailable_reason: string | null;
}

export interface ComparisonRunTiming {
  attempt_id: string;
  complete_observed_interval_millis: number | null;
  known_partial_interval_millis: number | null;
  complete_epochs: number;
  missing_epochs: number;
  ongoing_epochs: number;
  never_executed_epochs: number;
  first_start_coverage_complete: boolean;
  invocations: ComparisonInvocationTiming[];
}

export interface ComparisonTaskTiming {
  task_id: string;
  state_revision: number;
  state: ComparisonTimingState;
  earliest_known_observed_start: string | null;
  first_start_coverage_complete: boolean;
  human_acceptance_at: string | null;
  elapsed_to_acceptance_millis: number | null;
  unavailable_reason: string | null;
  runs: ComparisonRunTiming[];
}

export type KnowledgeSourceSelector =
  | { kind: "historical"; source: HistoricalSourceKey }
  | { kind: "conversation"; source: ConversationSourceInput }
  | { kind: "finding"; parent: { kind: "explorer"; decision_id: string; attempt_id: string } | { kind: "single_agent_review"; delivery_id: string; role_result_id: string; attempt_id: string }; field: "summary" | "evidence" | "findings"; index: number | null; content_hash: string }
  | { kind: "repository"; commit: string; path: string }
  | { kind: "user_assertion" };
export interface KnowledgeSource {
  selector: KnowledgeSourceSelector;
  content_hash: string;
  identity_hash: string;
  repository_scope: { repository_path: string; repository_identity: string; registered_revision: string } | null;
}
export interface KnowledgeDraftBody { title: string; statement: string; category: string; tags: string[]; sources: KnowledgeSourceSelector[] }
export interface KnowledgeEntry { id: string; project_id: string; version: number; latest_draft_id: string | null; approved_revision_id: string | null; archived_at: string | null }
export interface KnowledgeRevision extends Omit<KnowledgeDraftBody, "sources"> { id: string; entry_id: string; parent_revision_id: string | null; sources: KnowledgeSource[]; author: string; content_hash: string; created_at: string }
export type KnowledgeFreshness = "verified" | "needs_revalidation" | "source_unavailable" | "user_assertion";
export interface KnowledgeObservation {
  revision_id: string; check_started_at: string; checked_at: string; state: KnowledgeFreshness; fingerprint: string; restore_operation_id?: string;
  sources_omitted?: number;
  sources: Array<{ identity_hash: string; original_content_hash: string; observed_content_hash: string | null; state: KnowledgeFreshness; reason: string }>;
}
export interface KnowledgeSelection { entry_id: string; revision_id: string; expected_entry_version: number; observation_fingerprint: string; acknowledged_warning: boolean }
export type KnowledgeConsumer =
  | { kind: "schedule"; schedule_id: string }
  | { kind: "task"; task_id: string; parent_attempt_id: string | null; continuation: string | null; parent_binding_id: string | null }
  | { kind: "conversation"; conversation_id: string | null; operation_kind: "start" | "submit" | "steer"; operation: KnowledgeConversationOperation };
export type KnowledgeConversationOperation =
  | { action: "start"; operation_id: string; admission_id: string; input: string }
  | { action: "submit"; operation_id: string; conversation_id: string; input: string }
  | { action: "steer"; operation_id: string; conversation_id: string; expected_turn_id: string; input: string };
export interface KnowledgePreviewRequest { project_id: string; consumer: KnowledgeConsumer; expected_consumer_version: number; user_text: string; selection: KnowledgeSelection[] }
export interface KnowledgePreview {
  block: string; block_hash: string; block_serialized_bytes: number; block_limit: number; selected_count: number; included_count: number; omitted_count: number;
  items: Array<{ selection: KnowledgeSelection; content_hash: string; source_identity_hash: string; freshness: KnowledgeFreshness; checked_at: string; warning: string | null; disposition: "included" | "omitted_byte_limit"; text_hash: string }>;
  effective_digest: string; fingerprint: string; requires_consumer_validation: boolean;
}
export interface KnowledgeConfirmation { request: KnowledgePreviewRequest; preview_fingerprint: string }
export interface KnowledgeManifest { id: string; project_id: string; binding: { kind: "task_attempt"; attempt_id: string } | { kind: "conversation_operation"; operation_id: string; assembled_input_hash: string; complete_operation_hash: string }; request: KnowledgePreviewRequest; preview: KnowledgePreview; sources: KnowledgeSource[][]; created_at: string }
export interface KnowledgeSearch { query: string; include_drafts: boolean; include_archived: boolean; after_entry_id: string | null; limit: number }
export interface KnowledgeSearchHit { entry: KnowledgeEntry; revision_id: string; title: string }
export interface KnowledgeLifecycleEvent { revision_id: string | null; replaced_revision_id: string | null; kind: string; actor: string; entry_version: number; created_at: string }
export type KnowledgeMutation =
  | { kind: "draft"; entry_id: string | null; expected_version: number | null; body: KnowledgeDraftBody }
  | { kind: "approve"; entry_id: string; expected_version: number; revision_id: string; replaces_revision_id: string | null }
  | { kind: "archive"; entry_id: string; expected_version: number };
export type KnowledgeCommand =
  | { kind: "mutate"; request: { operation_id: string; project_id: string; mutation: KnowledgeMutation } }
  | { kind: "revalidate"; project_id: string; operation_id: string; entry_id: string; revision_id: string; expected_version: number; expected_observation: string };
export type KnowledgeCommandResult =
  | (KnowledgeEntry & { operation_id: string })
  | (KnowledgeObservation & { operation_id: string })
  | { kind: "revalidation_confirmed"; operation_id: string; project_id: string; entry_id: string; revision_id: string; fingerprint: string };
export interface KnowledgeReadResults {
  search: KnowledgeSearchHit[]; entry: KnowledgeEntry; revision: KnowledgeRevision;
  source: { source: KnowledgeSource; text: string; checked_at: string };
  history: KnowledgeLifecycleEvent[]; freshness: KnowledgeObservation; manifest: KnowledgeManifest;
  conversation_consumer: { conversation_id: string; expected_consumer_version: number; state: string; generation: string; active_turn_id: string | null; binding_valid: boolean };
}
export type KnowledgeRead =
  | { kind: "search"; search: KnowledgeSearch }
  | { kind: "entry"; entry_id: string }
  | { kind: "revision" | "freshness"; entry_id: string; revision_id: string }
  | { kind: "source"; entry_id: string; revision_id: string; index: number }
  | { kind: "history"; entry_id: string; after_version: number }
  | { kind: "manifest"; manifest_id: string }
  | { kind: "conversation_consumer"; conversation_id: string };
export interface NextRunKnowledge {
  version: number; parent_attempt_id: string; continuation_kind: string; parent_result_binding_id: string; parent_review_binding_id: string | null;
  expected_task_version: number; confirmation: KnowledgeConfirmation | null; hold_reason: string | null;
}
export interface TaskKnowledge {
  selection: KnowledgeConfirmation | null; preparation: NextRunKnowledge | null; admission_hold: string | null; preview_user_text: string;
  manifests: Array<{ id: string; binding: KnowledgeManifest["binding"]; created_at: string; selected_count: number; included_count: number; omitted_count: number; availability: string; delivery: string }>;
}
export interface PrepareNextRunKnowledge {
  operation_id: string; project_id: string; task_id: string; parent_attempt_id: string; continuation_kind: string; expected_task_version: number;
  expected_preparation_version: number | null; parent_result_binding_id: string; parent_review_binding_id: string | null;
  selection: KnowledgeSelection[]; preview_fingerprint: string; action: "save_only" | "save_and_continue_rework";
}
