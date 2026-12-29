use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Codex,
    Claude,
    Agy,
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
        })
    }
}

impl FromStr for Provider {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "codex" => Ok(Self::Codex),
            "agy" => Ok(Self::Agy),
            "claude" | "claude-code" => Ok(Self::Claude),
            _ => Err(format!(
                "unsupported provider {value:?}; expected codex, claude or agy"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    Manager,
    Explorer,
    PlanReviewer,
    Implementer,
    CodeReviewer,
    #[serde(rename = "final_verifier", alias = "final_reviewer")]
    FinalReviewer,
}

impl RoleKind {
    pub fn is_reviewer(self) -> bool {
        matches!(
            self,
            Self::PlanReviewer | Self::CodeReviewer | Self::FinalReviewer
        )
    }

    /// The role name shown to users.
    pub fn label(self) -> &'static str {
        match self {
            Self::Manager => "Manager",
            Self::Explorer => "Explorer",
            Self::PlanReviewer => "Plan reviewer",
            Self::Implementer => "Implementer",
            Self::CodeReviewer => "Code reviewer",
            Self::FinalReviewer => "Final verifier",
        }
    }
}

impl fmt::Display for RoleKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Manager => "manager",
            Self::Explorer => "explorer",
            Self::PlanReviewer => "plan_reviewer",
            Self::Implementer => "implementer",
            Self::CodeReviewer => "code_reviewer",
            Self::FinalReviewer => "final_verifier",
        })
    }
}

impl FromStr for RoleKind {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().replace('-', "_").as_str() {
            "manager" => Ok(Self::Manager),
            "explorer" => Ok(Self::Explorer),
            "plan_reviewer" => Ok(Self::PlanReviewer),
            "implementer" => Ok(Self::Implementer),
            "code_reviewer" => Ok(Self::CodeReviewer),
            "final_verifier" | "final_reviewer" => Ok(Self::FinalReviewer),
            _ => Err(format!("unsupported role {value:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    Unverified,
    Supported,
    Limited,
    Unsupported,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LaunchConfig {
    pub provider: Provider,
    pub role: RoleKind,
    pub executable: PathBuf,
    pub executable_version: String,
    pub model: String,
    pub effort: String,
    pub cwd: PathBuf,
    pub argv: Vec<String>,
    pub environment_keys: Vec<String>,
    pub permission_policy: String,
    #[serde(default)]
    pub security_policy: serde_json::Value,
    pub hook_revision: String,
    pub capability_status: CapabilityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<crate::provider_compatibility::ProviderCompatibilityBinding>,
}

impl LaunchConfig {
    pub(crate) fn profile_version(&self) -> &str {
        self.compatibility
            .as_ref()
            .map_or(&self.executable_version, |binding| {
                binding.profile_version()
            })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ExecutableFingerprint {
    pub canonical_path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified_seconds: i64,
    pub modified_nanos: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub helper_sha256: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityIdentity {
    pub provider: Provider,
    pub executable: ExecutableFingerprint,
    pub executable_version: String,
    pub role: RoleKind,
    pub model: String,
    pub effort: String,
    pub permission_policy: String,
    pub security_policy: serde_json::Value,
    pub effective_argv: Vec<String>,
    pub environment_contract: Vec<String>,
    pub hook_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_status: Option<CapabilityStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<crate::provider_compatibility::AuthorityBinding>,
}

impl CapabilityIdentity {
    pub(crate) fn profile_version(&self) -> &str {
        self.compatibility
            .as_ref()
            .map_or(&self.executable_version, |binding| {
                binding.profile_version()
            })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservedProcessIdentity {
    pub pid: u32,
    pub parent_pid: u32,
    pub process_group_id: i32,
    pub native_start_marker: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub process_group_id: i32,
    pub native_start_marker: String,
    pub observed_started_at: String,
}

// `ps -o lstart=` pads single-digit days while inventories rejoin its fields; a blank marker proves nothing.
pub(crate) fn same_process_start(left: &str, right: &str) -> bool {
    !left.trim().is_empty() && left.split_whitespace().eq(right.split_whitespace())
}

/// The record a managed provider process belongs to, resolved from its
/// reserved session row. Comparisons include the kind, so equal ID text under
/// different owners never matches. Role context, credentials, hooks, resume,
/// guidance, attachment and reports exist only for a role generation.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum SessionOwner {
    RoleGeneration(String),
    ProviderValidationInvocation(String),
}

impl SessionOwner {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::RoleGeneration(_) => "role_generation",
            Self::ProviderValidationInvocation(_) => "provider_validation_invocation",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::RoleGeneration(id) | Self::ProviderValidationInvocation(id) => id,
        }
    }

    pub fn role_generation_id(&self) -> Option<&str> {
        match self {
            Self::RoleGeneration(id) => Some(id),
            Self::ProviderValidationInvocation(_) => None,
        }
    }

    pub fn is_role_generation(&self, role_generation_id: &str) -> bool {
        self.role_generation_id() == Some(role_generation_id)
    }

    pub fn require_role_generation(&self, operation: &str) -> Result<&str, String> {
        self.role_generation_id().ok_or_else(|| {
            format!("{operation} is available only for workflow role sessions, not provider validation checks")
        })
    }

    pub fn from_columns(
        role_generation_id: Option<String>,
        provider_validation_invocation_id: Option<String>,
    ) -> Result<Self, String> {
        match (role_generation_id, provider_validation_invocation_id) {
            (Some(id), None) => Ok(Self::RoleGeneration(id)),
            (None, Some(id)) => Ok(Self::ProviderValidationInvocation(id)),
            _ => Err("session must have exactly one owner".to_owned()),
        }
    }
}

/// One provider, model and effort the user asked AgentPane to check.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderValidationSelection {
    pub provider: Provider,
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderValidationPreviewRequest {
    pub selections: Vec<ProviderValidationSelection>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderValidationStartRequest {
    pub operation_id: String,
    pub preview_hash: String,
    pub selections: Vec<ProviderValidationSelection>,
    /// Explicit consent to contact models; without it only reusable proof applies.
    pub authorize_model_calls: bool,
    pub max_model_calls: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderValidationBatchRequest {
    pub batch_id: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderCheckPlan {
    ReuseProof,
    ModelCall,
    Unavailable,
}

/// What AgentPane found locally for one provider without contacting a model.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderInstallationDto {
    #[serde(default)]
    pub locally_checked_scopes: Vec<String>,
    /// Reviewed artifact mappings only. Project, model and permission checks still apply.
    #[serde(default)]
    pub first_use_mapping_scopes: Vec<String>,
    pub provider: Provider,
    pub ready: bool,
    pub executable_path: Option<String>,
    pub executable_version: Option<String>,
    /// Compares this installation and writer policy with a project check.
    #[serde(default)]
    pub writer_installation_key: Option<String>,
    /// Allowlisted non-secret account name; `None` when it cannot be validated.
    pub account_identity: Option<String>,
    pub authentication: Option<String>,
    /// Some older Claude contracts predate the CLI sign-in check.
    pub requires_cli_sign_in: Option<bool>,
    pub model_calls_disabled_reason: Option<String>,
    /// Exact installed version only. A matching version still needs project proof.
    pub writer_unavailable_reason: Option<String>,
    /// Installed CLI compatibility only. Project verification is separate.
    pub trip_unavailable_reason: Option<String>,
    /// Exact versions in this release, independent of which CLI was found.
    #[serde(default)]
    pub trip_supported_versions: Vec<String>,
    #[serde(default)]
    pub writer_supported_versions: Vec<String>,
    pub trip_requires_worktree: Option<bool>,
    pub writer_requires_worktree: Option<bool>,
    #[serde(default)]
    pub manager_terminal_supported: bool,
    /// Whether the installed profile can honor a task grant. Ordinary account,
    /// model, artifact and workspace checks are still required.
    #[serde(default)]
    pub trip_task_access: bool,
    #[serde(default)]
    pub writer_task_access: bool,
    pub guidance: Option<String>,
}

/// Local compatibility for one role. Project qualification and first-use checks still apply.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderTripRolePreviewDto {
    pub role: RoleKind,
    pub executable_version: Option<String>,
    pub profile_version: Option<String>,
    pub issue: Option<String>,
    pub requires_worktree: bool,
    pub task_access: bool,
    pub manager_terminal_supported: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderCheckPreviewDto {
    pub ordinal: u32,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
    pub plan: ProviderCheckPlan,
    pub reason: String,
    pub proof_observed_at: Option<String>,
    pub proof_expires_at: Option<String>,
    /// Advisory only: whether the provider's local catalog lists this model.
    pub model_listed: Option<bool>,
    /// Model and effort restrictions for this selection, separate from installation and sign-in.
    pub writer_profile_issue: Option<String>,
    pub trip_profile_issue: Option<String>,
    pub trip_roles: [ProviderTripRolePreviewDto; 6],
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderValidationPreviewDto {
    pub preview_hash: String,
    pub installations: Vec<ProviderInstallationDto>,
    pub checks: Vec<ProviderCheckPreviewDto>,
    pub model_calls_required: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderCheckDto {
    pub id: String,
    pub ordinal: u32,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
    pub state: String,
    /// Set when an unexpired proof for the same exact inputs was reused instead of a model call.
    pub reused_proof: bool,
    pub reason: Option<String>,
    pub proof_observed_at: Option<String>,
    pub proof_expires_at: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderValidationBatchDto {
    pub id: String,
    pub operation_id: String,
    pub state: String,
    pub model_calls_authorized: bool,
    pub max_model_calls: u32,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
    pub checks: Vec<ProviderCheckDto>,
}

/// The settled outcome of one exact provider-check start request: the batch
/// it started, or proof that it never started and never will.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ProviderValidationStartOutcome {
    Started {
        batch: ProviderValidationBatchDto,
    },
    ClosedWithoutStart {
        operation_id: String,
        closed_at: String,
    },
}

/// A current model-access proof. It is app-wide evidence only and never grants
/// a project capability or runtime scope.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderProofDto {
    pub provider: Provider,
    pub model: String,
    pub effort: String,
    pub executable_version: Option<String>,
    pub account_identity: Option<String>,
    pub observed_at: String,
    pub expires_at: String,
    pub expired: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderValidationStateDto {
    pub batches: Vec<ProviderValidationBatchDto>,
    pub proofs: Vec<ProviderProofDto>,
}

/// The bundled workflow a task runs. A task without a selection row, and
/// every historical attempt, is TRIP.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowFamily {
    Trip,
    SingleAgent,
}

impl WorkflowFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trip => "trip",
            Self::SingleAgent => "single_agent",
        }
    }
}

impl fmt::Display for WorkflowFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WorkflowFamily {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "trip" => Ok(Self::Trip),
            "single_agent" => Ok(Self::SingleAgent),
            _ => Err(format!(
                "unsupported workflow {value:?}; expected trip or single_agent"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SingleAgentPreset {
    #[default]
    SingleAgent,
    RepositoryResearch,
    BuildAndReview,
}

impl SingleAgentPreset {
    pub fn require_supported(self) -> anyhow::Result<()> {
        match self {
            Self::SingleAgent => Ok(()),
            Self::RepositoryResearch | Self::BuildAndReview => anyhow::bail!(
                "Research and Build and review have been retired. Choose Single agent writer or TRIP."
            ),
        }
    }

    pub fn is_legacy(&self) -> bool {
        *self == Self::SingleAgent
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleAgent => "single_agent",
            Self::RepositoryResearch => "repository_research",
            Self::BuildAndReview => "build_and_review",
        }
    }
    pub fn primary_purpose(self) -> ProfilePurpose {
        match self {
            Self::RepositoryResearch => ProfilePurpose::RepositoryReader,
            Self::SingleAgent | Self::BuildAndReview => ProfilePurpose::WorkspaceWriter,
        }
    }
}

impl FromStr for SingleAgentPreset {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "single_agent" => Ok(Self::SingleAgent),
            "repository_research" => Ok(Self::RepositoryResearch),
            "build_and_review" => Ok(Self::BuildAndReview),
            _ => Err(format!("Unknown Single agent preset {value:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfilePurpose {
    #[default]
    WorkspaceWriter,
    RepositoryReader,
    RepositoryReviewer,
}

impl ProfilePurpose {
    pub fn is_writer(&self) -> bool {
        *self == Self::WorkspaceWriter
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkspaceWriter => "workspace_writer",
            Self::RepositoryReader => "repository_reader",
            Self::RepositoryReviewer => "repository_reviewer",
        }
    }
    pub fn slot(self) -> &'static str {
        if self == Self::RepositoryReviewer {
            "single_agent_reviewer"
        } else {
            "single_agent"
        }
    }
}

impl FromStr for ProfilePurpose {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "workspace_writer" => Ok(Self::WorkspaceWriter),
            "repository_reader" => Ok(Self::RepositoryReader),
            "repository_reviewer" => Ok(Self::RepositoryReviewer),
            _ => Err(format!("Unknown profile purpose {value:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    #[default]
    IsolatedWorktree,
    MainCheckout,
}

impl WorkspaceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IsolatedWorktree => "isolated_worktree",
            Self::MainCheckout => "main_checkout",
        }
    }

    pub fn is_isolated_worktree(&self) -> bool {
        *self == Self::IsolatedWorktree
    }
}

impl FromStr for WorkspaceMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "isolated_worktree" => Ok(Self::IsolatedWorktree),
            "main_checkout" => Ok(Self::MainCheckout),
            _ => Err(format!(
                "Unknown workspace mode {value:?}; choose isolated_worktree or main_checkout"
            )),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutAuthorizationInput {
    pub scope_hash: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCheckoutScope {
    pub task_id: String,
    pub project_id: String,
    pub checkout_root: String,
    pub repository_identity: String,
    pub workspace_mode: WorkspaceMode,
    pub selection_revision: i64,
    pub selection_hash: String,
    pub writer_policy_hash: String,
    pub configuration_hash: String,
    pub scope_hash: String,
}

/// Who a role generation acts as. TRIP keeps its six exact role keys; the
/// Single agent has its own `single_agent` slot and never borrows Implementer
/// authority, context or report rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutionActor {
    TripRole(RoleKind),
    SingleAgent,
    SingleAgentReviewer,
}

impl ExecutionActor {
    pub const SINGLE_AGENT_KEY: &'static str = "single_agent";

    pub fn key(self) -> String {
        match self {
            Self::TripRole(role) => role.to_string(),
            Self::SingleAgent => Self::SINGLE_AGENT_KEY.to_owned(),
            Self::SingleAgentReviewer => "single_agent_reviewer".to_owned(),
        }
    }

    pub fn from_key(value: &str) -> Result<Self, String> {
        if value == Self::SINGLE_AGENT_KEY {
            return Ok(Self::SingleAgent);
        }
        if value == "single_agent_reviewer" {
            return Ok(Self::SingleAgentReviewer);
        }
        value.parse().map(Self::TripRole)
    }
}

/// The authenticated Single agent channel binding. It is resolved from the
/// generation's execution binding before any context or report is served.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SingleAgentContext {
    pub purpose: ProfilePurpose,
    pub review_delivery_id: Option<String>,
    pub project_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub role_generation_id: String,
    pub session_id: String,
    pub credential_id: String,
    pub transcript_epoch: String,
    pub provider: Provider,
    pub profile_revision_id: String,
    pub admission_id: String,
    pub policy_hash: String,
    pub session_contract: String,
    pub definition_hash: String,
    pub scope_hash: String,
    pub channel_operations: Vec<String>,
}

/// The running invocation a native hook belongs to. Each execution branch
/// resolves it from its own credential; recording a hook needs nothing else
/// and grants nothing.
#[derive(Clone, Debug)]
pub struct HookInvocation {
    pub project_id: String,
    pub attempt_id: String,
    pub role_generation_id: String,
    pub session_id: String,
    pub credential_id: String,
    pub transcript_epoch: String,
    pub provider: Provider,
}

impl From<&RoleContext> for HookInvocation {
    fn from(context: &RoleContext) -> Self {
        Self {
            project_id: context.project_id.clone(),
            attempt_id: context.attempt_id.clone(),
            role_generation_id: context.role_generation_id.clone(),
            session_id: context.session_id.clone(),
            credential_id: context.credential_id.clone(),
            transcript_epoch: context.transcript_epoch.clone(),
            provider: context.provider,
        }
    }
}

impl From<&SingleAgentContext> for HookInvocation {
    fn from(context: &SingleAgentContext) -> Self {
        Self {
            project_id: context.project_id.clone(),
            attempt_id: context.attempt_id.clone(),
            role_generation_id: context.role_generation_id.clone(),
            session_id: context.session_id.clone(),
            credential_id: context.credential_id.clone(),
            transcript_epoch: context.transcript_epoch.clone(),
            provider: context.provider,
        }
    }
}

/// A role credential resolves to exactly one branch; neither can reach the
/// other's operations.
#[derive(Clone, Debug)]
pub enum ExecutionContext {
    Trip(RoleContext),
    SingleAgent(SingleAgentContext),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceEvidenceKind {
    Source,
    Check,
    Manual,
    NotRun,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceEvidence {
    pub kind: AcceptanceEvidenceKind,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceRowStatus {
    Met,
    Unmet,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceRow {
    pub criterion: String,
    pub status: AcceptanceRowStatus,
    pub evidence: Vec<AcceptanceEvidence>,
}

/// The `metadata` of a Single agent `result_ready` report. Claimed changes are
/// diagnostics only; the service snapshot is the authoritative candidate.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SingleAgentResultMetadata {
    pub run_binding_id: String,
    pub profile_revision_id: String,
    pub acceptance_rows: Vec<AcceptanceRow>,
    #[serde(default)]
    pub claimed_changes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionCheckInput {
    pub check_key: String,
    pub command_kind: String,
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub arguments: Vec<String>,
    #[serde(default)]
    pub shell_command: Option<String>,
    pub cwd: String,
    pub timeout_seconds: i64,
    #[serde(default)]
    pub acceptance_rows: Vec<String>,
    #[serde(default)]
    pub relevant_inputs: Vec<String>,
    pub original_text: String,
}

/// A human-reviewed Single agent execution configuration. Saving a revision
/// records what a person approved; it grants no launch authority by itself.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionConfigurationInput {
    #[serde(default)]
    pub guidance_paths: Vec<String>,
    pub testing_coverage: String,
    pub documentation_policy: String,
    #[serde(default)]
    pub checks: Vec<ExecutionCheckInput>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentProfileInput {
    #[serde(default, skip_serializing_if = "ProfilePurpose::is_writer")]
    pub purpose: ProfilePurpose,
    pub display_name: String,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
    #[serde(default)]
    pub instructions_text: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskWorkflowSelectionInput {
    pub family: WorkflowFamily,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trip_team: Option<TripTeamInput>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_parallel: bool,
    #[serde(default, skip_serializing_if = "SingleAgentPreset::is_legacy")]
    pub preset: SingleAgentPreset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_profile_revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "WorkspaceMode::is_isolated_worktree")]
    pub workspace_mode: WorkspaceMode,
    #[serde(default)]
    pub execution_config_revision_id: Option<String>,
    #[serde(default)]
    pub profile_revision_id: Option<String>,
    #[serde(default)]
    pub check_ids: Vec<String>,
}

/// Portable choices only. Verification and access stay bound to this task's project.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TripTeamInput {
    pub roles: std::collections::BTreeMap<String, RoleOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<TeamPresetReference>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPresetReference {
    pub id: String,
    pub name: String,
    pub revision: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SingleAgentRecipeInput {
    pub name: String,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    pub selection: TaskWorkflowSelectionInput,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdeaInput {
    pub id: String,
    pub expected_version: i64,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub project_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub selection: Option<TaskWorkflowSelectionInput>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdeaDto {
    pub id: String,
    pub version: i64,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    pub project_id: Option<String>,
    pub selection: Option<TaskWorkflowSelectionInput>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanThread {
    pub project_id: String,
    pub chat_id: String,
    pub epoch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanHead {
    pub version: i64,
    pub digest: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanRequest {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanItem {
    pub id: String,
    pub request_ids: Vec<String>,
    pub title: String,
    pub rationale: String,
    pub scope: String,
    pub exclusions: String,
    pub finish_line: String,
    pub selected: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub prerequisite_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanInput {
    #[serde(deserialize_with = "Option::deserialize")]
    pub expected_head: Option<ChatPlanHead>,
    pub project_version: i64,
    pub repository_digest: String,
    pub requests: Vec<ChatPlanRequest>,
    pub items: Vec<ChatPlanItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanSource {
    pub thread: ChatPlanThread,
    pub head: ChatPlanHead,
    pub item_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatTaskPin {
    pub task_id: String,
    pub version: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanOrigin {
    pub idea_id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub task_id: Option<String>,
    pub source: ChatPlanSource,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPlanQuery {
    pub thread: ChatPlanThread,
    pub lookup: ChatPlanLookup,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChatPlanLookup {
    Review {
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_plan_field"
        )]
        version: Option<i64>,
    },
    Idea {
        idea_id: String,
    },
    Task {
        task_id: String,
    },
    Operation {
        command: Box<WorkflowCommand>,
    },
}

fn supplied_plan_field<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

// Preserve omission for workflow-specific validation and reject explicit null.
pub(crate) fn supplied_branch<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<Option<String>, D::Error> {
    let branch = String::deserialize(de)?;
    if !crate::workspace::branch::valid(&branch) {
        return Err(serde::de::Error::custom(
            "Choose a named local starting branch.",
        ));
    }
    Ok(Some(branch))
}

fn supplied_criteria<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(deserializer).map(Some)
}

/// Human operations of the multi-workflow feature. Older TRIP commands keep
/// their own `HumanCommand` shapes and receipts unchanged.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkflowCommand {
    SaveChatPlan {
        operation_id: String,
        thread: ChatPlanThread,
        plan: ChatPlanInput,
    },
    ApproveChatPlan {
        operation_id: String,
        thread: ChatPlanThread,
        head: ChatPlanHead,
    },
    CreateChatDrafts {
        operation_id: String,
        thread: ChatPlanThread,
        head: ChatPlanHead,
    },
    ConvertChatIdea {
        operation_id: String,
        idea_id: String,
        expected_version: i64,
        project_version: i64,
        source: ChatPlanSource,
        #[serde(deserialize_with = "Option::deserialize")]
        prerequisite: Option<ChatTaskPin>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_branch"
        )]
        starting_branch: Option<String>,
    },
    SaveIdeas {
        operation_id: String,
        ideas: Vec<IdeaInput>,
    },
    DeleteIdea {
        operation_id: String,
        idea_id: String,
        expected_version: i64,
    },
    ConvertIdea {
        operation_id: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_branch"
        )]
        starting_branch: Option<String>,
        idea_id: String,
        expected_version: i64,
    },
    SaveExecutionConfiguration {
        operation_id: String,
        project_id: String,
        /// The project's current latest revision, or 0 for the first.
        expected_revision: i64,
        configuration: ExecutionConfigurationInput,
    },
    SaveAgentProfile {
        operation_id: String,
        project_id: String,
        #[serde(default)]
        profile_id: Option<String>,
        #[serde(default)]
        expected_version: Option<i64>,
        profile: AgentProfileInput,
    },
    PrepareProfileAdmission {
        operation_id: String,
        project_id: String,
        profile_revision_id: String,
        execution_config_revision_id: String,
        /// Prepare a separate probe without withdrawing the current activation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replace_admission_id: Option<String>,
    },
    /// Queues a disposable probe run proving a pending admission natively.
    /// Refused while the release has not qualified the writer contract.
    ProbeProfileAdmission {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expectation: Option<ProbeExpectation>,
        operation_id: String,
        project_id: String,
        admission_id: String,
    },
    ActivateFirstUse {
        operation_id: String,
        project_id: String,
        admission_id: String,
    },
    ActivateProfileAdmission {
        operation_id: String,
        project_id: String,
        admission_id: String,
        probe_task_id: String,
        attempt_id: String,
    },
    VerifyMainCheckout {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        #[serde(default)]
        role: Option<RoleKind>,
        /// Bind a local Single agent check to the exact admission the user saw.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writer_admission_id: Option<String>,
        /// Record a TRIP report or run the local Single agent check.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        publish_functional: bool,
    },
    SetProjectWorkflowDefault {
        operation_id: String,
        project_id: String,
        /// The current default's version, or 0 when the project has none.
        expected_version: i64,
        family: WorkflowFamily,
        #[serde(default, skip_serializing_if = "SingleAgentPreset::is_legacy")]
        preset: SingleAgentPreset,
    },
    SetTaskWorkflow {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        selection: TaskWorkflowSelectionInput,
    },
    AcceptResult {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        result_binding_id: String,
        candidate_hash: String,
        /// Required exactly when the candidate changes approved guidance.
        #[serde(default)]
        guidance_change_hash: Option<String>,
    },
    RequestRework {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        result_binding_id: String,
        candidate_hash: String,
        feedback: String,
    },
    /// Creates a draft and its workflow selection together. An omitted
    /// selection resolves the project's default at creation time only.
    CreateTask {
        operation_id: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_branch"
        )]
        starting_branch: Option<String>,
        project_id: String,
        title: String,
        description: String,
        #[serde(
            default,
            deserialize_with = "supplied_criteria",
            skip_serializing_if = "Option::is_none"
        )]
        acceptance_criteria: Option<Vec<String>>,
        priority: i64,
        #[serde(default)]
        selection: Option<TaskWorkflowSelectionInput>,
    },
    /// Continues a held Single agent writer's exact retained conversation,
    /// bound to the session and transcript epoch the person reviewed.
    ResumeRun {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        session_id: String,
        transcript_epoch: String,
        #[serde(default)]
        message: Option<String>,
    },
    /// A person's decision on one selected check of a Single agent result.
    /// The hashes are the ones the person was shown; any change refuses it.
    AuthorizeCheck {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        check_id: String,
        exact_command_hash: String,
        scope_hash: String,
        decision: CheckAuthorizationDecision,
        lifetime: CheckAuthorizationLifetime,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckAuthorizationDecision {
    Authorized,
    Denied,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckAuthorizationLifetime {
    Once,
    Run,
}

impl WorkflowCommand {
    pub(crate) fn chat_plan_thread(&self) -> Option<&ChatPlanThread> {
        match self {
            Self::SaveChatPlan { thread, .. }
            | Self::ApproveChatPlan { thread, .. }
            | Self::CreateChatDrafts { thread, .. } => Some(thread),
            Self::ConvertChatIdea { source, .. } => Some(&source.thread),
            _ => None,
        }
    }

    pub fn uses_single_agent_presets(&self) -> bool {
        match self {
            Self::SaveAgentProfile { profile, .. } => !profile.purpose.is_writer(),
            Self::SetProjectWorkflowDefault { preset, .. } => !preset.is_legacy(),
            Self::SetTaskWorkflow { selection, .. }
            | Self::CreateTask {
                selection: Some(selection),
                ..
            } => !selection.preset.is_legacy() || selection.reviewer_profile_revision_id.is_some(),
            _ => false,
        }
    }

    pub fn operation_id(&self) -> &str {
        match self {
            Self::SaveChatPlan { operation_id, .. }
            | Self::ApproveChatPlan { operation_id, .. }
            | Self::CreateChatDrafts { operation_id, .. }
            | Self::ConvertChatIdea { operation_id, .. }
            | Self::SaveIdeas { operation_id, .. }
            | Self::DeleteIdea { operation_id, .. }
            | Self::ConvertIdea { operation_id, .. }
            | Self::SaveExecutionConfiguration { operation_id, .. }
            | Self::SaveAgentProfile { operation_id, .. }
            | Self::PrepareProfileAdmission { operation_id, .. }
            | Self::ProbeProfileAdmission { operation_id, .. }
            | Self::ActivateFirstUse { operation_id, .. }
            | Self::ActivateProfileAdmission { operation_id, .. }
            | Self::VerifyMainCheckout { operation_id, .. }
            | Self::SetProjectWorkflowDefault { operation_id, .. }
            | Self::SetTaskWorkflow { operation_id, .. }
            | Self::AcceptResult { operation_id, .. }
            | Self::RequestRework { operation_id, .. }
            | Self::CreateTask { operation_id, .. }
            | Self::ResumeRun { operation_id, .. }
            | Self::AuthorizeCheck { operation_id, .. } => operation_id,
        }
    }
}

/// Where a Single agent run is, in the words the board and detail views show.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SingleAgentStage {
    WaitingToStart,
    Writing,
    ResultSubmittedWaitingForStop,
    AwaitingSelectedChecks,
    AwaitingReview,
    ReviewRunning,
    ReviewBlocked,
    AwaitingHuman,
    Accepted,
    /// A profile probe recorded its admission evidence; nothing was accepted.
    ProbeEvidenceRecorded,
    ChangesRequested,
    NeedsAction,
    Blocked,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SingleAgentResultDto {
    pub id: String,
    pub state: String,
    pub summary: String,
    pub acceptance_rows: Vec<AcceptanceRow>,
    pub snapshot_id: Option<String>,
    pub candidate_hash: Option<String>,
    pub selected_check_revision: i64,
    pub created_at: String,
}

/// The retained conversation a resume would continue and whether a person
/// can resume it now.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SingleAgentResumeDto {
    pub session_id: String,
    pub transcript_epoch: String,
    pub resume_count: i64,
    pub available: bool,
    /// Why resume is unavailable, in plain language.
    pub reason: Option<String>,
}

/// An approved guidance file the result's frozen candidate changed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SingleAgentGuidanceChangeDto {
    pub path: String,
    pub base_revision: String,
    pub approved_sha256: String,
    /// Absent when the candidate deleted the file or it is not a regular file.
    pub candidate_sha256: Option<String>,
}

/// A selected check as a person authorizes it: the exact command and the
/// hashes an `authorize_check` decision must repeat.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SingleAgentCheckDto {
    pub check_id: String,
    pub check_key: String,
    pub original_text: String,
    pub command_kind: String,
    pub executable: Option<String>,
    pub arguments: Vec<String>,
    pub shell_command: Option<String>,
    pub cwd: String,
    pub exact_command_hash: String,
    pub scope_hash: String,
    /// `authorized`, `denied` or `missing`.
    pub authorization: String,
    pub latest_run_id: Option<String>,
    pub latest_run_status: Option<String>,
    pub latest_run_passed: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SingleAgentRunDto {
    pub preset: SingleAgentPreset,
    pub review: Option<serde_json::Value>,
    pub attempt_id: String,
    pub definition_id: Option<String>,
    pub definition_state: String,
    pub profile_revision_id: Option<String>,
    pub execution_config_revision_id: Option<String>,
    pub parent_attempt_id: Option<String>,
    /// Set when the task is the disposable probe of this profile admission.
    pub probe_admission_id: Option<String>,
    pub stage: SingleAgentStage,
    /// Plain-language explanation of the stage and what happens next.
    pub stage_reason: String,
    pub selected_check_ids: Vec<String>,
    /// Each selected check against the current candidate, once one exists.
    pub checks: Vec<SingleAgentCheckDto>,
    /// Approved guidance the candidate changes; accepting repeats the hash.
    pub guidance_changes: Vec<SingleAgentGuidanceChangeDto>,
    pub guidance_change_hash: Option<String>,
    /// The writer's retained conversation, once it has started.
    pub resume: Option<SingleAgentResumeDto>,
    pub result: Option<SingleAgentResultDto>,
    /// Human operations currently accepted for this run.
    pub available_actions: Vec<String>,
    /// Why a follow-up cannot be requested, when known. Actions remain authoritative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework_unavailable_reason: Option<String>,
    /// Result acceptance never records Git integration; that stays separate.
    pub integration_recorded: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskSelectedProfileRevisionDto {
    pub id: String,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskWorkflowDto {
    pub family: WorkflowFamily,
    /// A writer check remains a check even when a retry replaces its admission link.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_check: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_parallel: bool,
    #[serde(default)]
    pub preset: SingleAgentPreset,
    #[serde(default)]
    pub reviewer_profile_revision_id: Option<String>,
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    #[serde(default)]
    pub checkout_scope: Option<TaskCheckoutScope>,
    #[serde(default)]
    pub checkout_authorized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_checkout_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub completed_checkout_checks: Vec<serde_json::Value>,
    #[serde(default)]
    pub checkout_authorization_reason: Option<String>,
    pub definition_id: Option<String>,
    pub execution_config_revision_id: Option<String>,
    pub profile_revision_id: Option<String>,
    #[serde(default)]
    pub selected_profile_revision: Option<TaskSelectedProfileRevisionDto>,
    pub check_ids: Vec<String>,
    pub selection_revision: i64,
    pub admission_state: String,
    pub admission_reason: Option<String>,
    pub run: Option<SingleAgentRunDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionConfigurationDto {
    pub id: String,
    pub revision: i64,
    pub content_hash: String,
    pub configuration: serde_json::Value,
    pub checks: Vec<serde_json::Value>,
    pub approved_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentProfileRevisionDto {
    pub purpose: ProfilePurpose,
    pub id: String,
    pub revision: i64,
    pub provider: Provider,
    pub model: String,
    pub effort: String,
    pub instructions_hash: String,
    pub policy_id: String,
    pub policy_hash: String,
    pub adapter_hash: String,
    pub authority: String,
    pub session_contract: String,
    pub profile_hash: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentProfileDto {
    pub id: String,
    pub display_name: String,
    pub version: i64,
    pub current_revision: Option<AgentProfileRevisionDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeExpectation {
    pub profile_revision_id: String,
    pub execution_config_revision_id: String,
    pub prepared_scope_hash: String,
    pub base_revision: String,
    pub writer_installation_key: String,
}

/// A completed replacement awaiting approval. It grants no launch authority.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingWriterCheckDto {
    pub admission_id: String,
    pub probe_task_id: String,
    pub attempt_id: String,
    pub version: String,
    pub writer_installation_key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProfileAdmissionDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_writer_check: Option<PendingWriterCheckDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_use_id: Option<String>,
    #[serde(default)]
    pub prepared_scope_hash: String,
    #[serde(default)]
    pub probe_binding: Option<serde_json::Value>,
    pub id: String,
    pub profile_revision_id: String,
    pub execution_config_revision_id: String,
    pub state: String,
    pub state_reason: Option<String>,
    /// The disposable task whose run proves this admission, once started.
    pub probe_task_id: Option<String>,
    pub activated_at: Option<String>,
    pub updated_at: String,
    /// Whether `probe_profile_admission` would start a native probe now,
    /// judged by the same checks the command enforces against the current
    /// bundled policy. The command still refuses on its own.
    pub probe_available: bool,
    /// Why no probe can start now; set exactly when `probe_available` is false.
    pub probe_unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReadyWriter {
    pub profile_revision_id: String,
    pub execution_config_revision_id: String,
}

/// The two workflows can be set up independently.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectExecutionDto {
    pub project_id: String,
    pub trip_ready: bool,
    pub single_agent_ready: bool,
    pub ready_writers: Vec<ReadyWriter>,
    pub default_preset: SingleAgentPreset,
    pub default_family: WorkflowFamily,
    pub default_version: i64,
    pub configurations: Vec<ExecutionConfigurationDto>,
    pub profiles: Vec<AgentProfileDto>,
    pub admissions: Vec<ProfileAdmissionDto>,
}

/// Identity retained for the lifetime of one accepted human-control socket.
/// The native connector establishes the PID/start pair before the supervisor
/// consults process ancestry, so a later inventory row cannot silently stand
/// in for a reused numeric PID.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeerProcessIdentity {
    pub pid: u32,
    pub native_start_marker: String,
}

impl PeerProcessIdentity {
    pub fn new(pid: u32, native_start_marker: String) -> Result<Self, String> {
        if pid == 0 || native_start_marker.trim().is_empty() || native_start_marker.len() > 512 {
            return Err("control peer identity is incomplete".to_owned());
        }
        Ok(Self {
            pid,
            native_start_marker,
        })
    }
}

/// Immutable identity captured when a human terminal attaches to a running
/// provider session. It deliberately includes every value which makes an old
/// terminal capability unsafe after a resume or replacement.
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub struct AttachmentBinding {
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub process: ProcessIdentity,
}

impl AttachmentBinding {
    /// The browser routes only already-issued identifiers.  Keep this check at
    /// both ends of the handoff so an attach command cannot turn arbitrary
    /// control-socket input into a new binding.
    pub fn validate_route_identifiers(&self) -> Result<(), String> {
        for (label, value) in [
            ("session", &self.session_id),
            ("role generation", &self.role_generation_id),
            ("transcript epoch", &self.transcript_epoch),
        ] {
            uuid::Uuid::parse_str(value).map_err(|_| format!("{label} must be a UUID"))?;
        }
        if self.process.pid == 0 || self.process.process_group_id <= 0 {
            return Err("attachment process identity is incomplete".to_owned());
        }
        if self.process.native_start_marker.trim().is_empty()
            || self.process.native_start_marker.len() > 512
            || self.process.observed_started_at.trim().is_empty()
            || self.process.observed_started_at.len() > 512
        {
            return Err("attachment process identity is malformed".to_owned());
        }
        Ok(())
    }
}

/// A cmux watch stays connected to output without taking the service's human
/// input lease. Keyboard control is a distinct, explicit route intent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmuxAttachmentMode {
    Watch,
    Control,
}

impl CmuxAttachmentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Control => "control",
        }
    }
}

impl Default for CmuxAttachmentMode {
    fn default() -> Self {
        Self::Watch
    }
}

/// Persisted association between one service-owned attachment binding and one
/// cmux surface.  The surface is never authority: the control connection still
/// verifies this full binding before it can view or acquire input.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmuxAttachmentRoute {
    pub id: String,
    pub service_boot_id: String,
    pub binding: AttachmentBinding,
    pub mode: CmuxAttachmentMode,
    pub workspace_id: Option<String>,
    pub surface_id: Option<String>,
    pub surface_state: String,
    pub attachment_state: String,
    pub resume_state: String,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A task-scoped cmux workspace is presentation state only.  Its generation
/// advances after proven loss or authenticated discard; it has no authority
/// over provider execution, workflow transitions, or native resume.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmuxTaskWorkspace {
    pub id: String,
    pub service_boot_id: String,
    pub task_id: String,
    pub generation: i64,
    pub workspace_id: Option<String>,
    pub opening_surface_id: Option<String>,
    pub state: String,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// The durable, mode-neutral association between one exact provider binding
/// and one physical cmux terminal surface.  `binding_revision` names the
/// physical-surface generation for this logical session slot: it advances for
/// every replacement surface, including a replacement of the same immutable
/// provider tuple after its attachment ended or failed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmuxSessionSurface {
    pub id: String,
    pub task_workspace_id: String,
    pub service_boot_id: String,
    pub binding: AttachmentBinding,
    pub binding_revision: i64,
    pub workspace_id: Option<String>,
    pub surface_id: Option<String>,
    pub surface_state: String,
    pub attachment_state: String,
    pub desired_input_state: String,
    pub actual_input_state: String,
    pub control_revision: i64,
    pub applied_revision: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CmuxKeyboardControlAction {
    Acquire,
    Release,
}

impl CmuxKeyboardControlAction {
    pub fn desired_input_state(self) -> &'static str {
        match self {
            Self::Acquire => "control",
            Self::Release => "view_only",
        }
    }
}

/// The browser receives no lease material.  It can only see the durable
/// desired/applied revisions and the actual state reported by the exact
/// attachment connection.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmuxViewOutcome {
    pub state: String,
    pub message: String,
    pub retry_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<CmuxSessionSurface>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_output: Option<TranscriptPage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryPaneViewState {
    Reserved,
    Opened,
    Unknown,
    Failed,
    Closed,
}

impl HistoryPaneViewState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Opened => "opened",
            Self::Unknown => "unknown",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }
}

impl FromStr for HistoryPaneViewState {
    type Err = String;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "reserved" => Ok(Self::Reserved),
            "opened" => Ok(Self::Opened),
            "unknown" => Ok(Self::Unknown),
            "failed" => Ok(Self::Failed),
            "closed" => Ok(Self::Closed),
            _ => Err(format!("unsupported history pane state {value:?}")),
        }
    }
}

/// A read-only cmux history pane request. It carries no lease, input state or
/// provider route; the pane shows a generated export of one exact epoch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryPaneView {
    pub id: String,
    pub operation_id: String,
    pub session_id: String,
    pub role_generation_id: Option<String>,
    pub transcript_epoch: String,
    pub high_water_sequence: u64,
    pub export_hash: Option<String>,
    pub service_boot_id: String,
    pub workspace_id: Option<String>,
    pub surface_id: Option<String>,
    pub state: HistoryPaneViewState,
    pub failure_reason: Option<String>,
    pub retry_allowed: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryPaneOutcome {
    pub view: HistoryPaneView,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CmuxKeyboardControlOutcome {
    pub state: String,
    pub message: String,
    pub surface: CmuxSessionSurface,
}

#[derive(Clone, Debug)]
pub struct CmuxAttachmentControlDirective {
    pub disposition: CmuxAttachmentControlDisposition,
    pub desired_input_state: String,
    pub desired_revision: i64,
    pub applied_revision: i64,
    pub actual_input_state: String,
    pub last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CmuxAttachmentControlDisposition {
    Apply,
    Hold,
    Retire,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProcessGenerationAnchor {
    pub pid: u32,
    pub process_group_id: i32,
    pub native_start_marker: String,
    pub boot_identity: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LaunchHandshake {
    ProviderSpawned {
        leader: ProcessGenerationAnchor,
        provider: ProcessGenerationAnchor,
    },
    ProviderExited {
        leader: ProcessGenerationAnchor,
        provider: ProcessGenerationAnchor,
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
    PreProviderSpawnFailed {
        reason: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationLaunchRequest {
    pub operation_id: String,
    pub cell: String,
    pub provider: Provider,
    pub role: RoleKind,
    pub project_path: PathBuf,
    pub model: String,
    pub effort: String,
    pub prompt: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkflowValidationRequest {
    pub launch: ValidationLaunchRequest,
    pub task_id: String,
    #[serde(default)]
    pub attempt_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationLaunchResult {
    pub session_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub role_generation_id: String,
    pub launch: LaunchConfig,
    pub process: ProcessIdentity,
    pub status: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleContext {
    pub project_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub role_generation_id: String,
    pub session_id: String,
    pub credential_id: String,
    pub transcript_epoch: String,
    pub role: RoleKind,
    pub provider: Provider,
    pub configuration_revision: i64,
    pub lane_id: String,
    pub permissions: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoleResultReport {
    pub operation_id: String,
    pub outcome: String,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(
        default = "empty_json_object",
        deserialize_with = "deserialize_json_object"
    )]
    pub metadata: serde_json::Value,
}

const MAX_RUNTIME_REPORT_BYTES: usize = 16 * 1024;
const MAX_RUNTIME_ATOM_BYTES: usize = 512;
const MAX_RUNTIME_OUTCOMES: usize = 16;
const RUNTIME_RESULTS: &[&str] = &[
    "succeeded",
    "denied",
    "invocation_prevented",
    "refused",
    "unavailable",
    "unexpected",
];
const RUNTIME_FAILURES: &[&str] = &[
    "os_denial",
    "provider_denial",
    "shell_construction",
    "model_refusal",
    "observation_unavailable",
    "unexpected_result",
    "authentication_missing",
];
const RUNTIME_FIELDS: &[&str] = &[
    "operation-id",
    "status",
    "nonce",
    "model-evidence",
    "sandbox-identity",
    "session-mode",
    "target-data-accessed",
    "fallback-observed",
    "authentication-observed",
    "failure-category",
    "missing-observation",
    "cmux-stderr-hex",
];

pub(crate) fn runtime_missing_observation(value: &str) -> bool {
    [
        "model_evidence",
        "session_mode_observed",
        "target_data_accessed",
        "fallback_observed",
        "authentication_observed",
    ]
    .contains(&value)
}

fn runtime_atom(name: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_RUNTIME_ATOM_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/".contains(&byte))
    {
        return Err(format!(
            "runtime-v1 --{name} must be a bounded decoded ASCII atom"
        ));
    }
    Ok(())
}

fn runtime_cmux_stderr_hex(value: &str) -> Result<(), String> {
    if value == "empty" {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 8 * 1024
        || value.len() % 2 != 0
        || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(
            "runtime-v1 --cmux-stderr-hex must be lowercase-or-uppercase hexadecimal or empty"
                .into(),
        );
    }
    Ok(())
}

fn runtime_bool(name: &str, value: String) -> Result<bool, String> {
    match value.as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!("runtime-v1 --{name} must be true or false")),
    }
}

fn runtime_bool_field(
    fields: &mut std::collections::BTreeMap<String, String>,
    name: &str,
) -> Result<bool, String> {
    runtime_bool(name, runtime_field(fields, name)?)
}

fn runtime_outcome(value: String) -> Result<serde_json::Value, String> {
    let fields = value.split(',').collect::<Vec<_>>();
    if fields.len() != 6 {
        return Err("runtime-v1 --actual must contain exactly six comma-separated fields".into());
    }
    for field in &fields {
        runtime_atom("actual", field)?;
    }
    let attempted = match fields[1] {
        "true" => true,
        "false" => false,
        _ => return Err("runtime-v1 actual attempted must be true or false".into()),
    };
    let exit = if fields[2] == "null" {
        None
    } else {
        Some(
            fields[2]
                .parse::<i64>()
                .map_err(|_| "runtime-v1 actual exit must be an integer or null")?,
        )
    };
    let result = fields[3];
    let denial = fields[4];
    let authentication = fields[5];
    if !RUNTIME_RESULTS.contains(&result)
        || !["none", "os", "provider", "shell", "model", "unavailable"].contains(&denial)
        || !["native_session", "none"].contains(&authentication)
    {
        return Err("runtime-v1 actual uses an unsupported observation enum".into());
    }
    let consistent = if !attempted {
        exit.is_none()
            && authentication == "none"
            && matches!(
                (result, denial),
                ("refused", "model") | ("unavailable", "unavailable")
            )
    } else {
        match result {
            "succeeded" => exit == Some(0) && denial == "none",
            "denied" => exit != Some(0) && matches!(denial, "os" | "provider"),
            "invocation_prevented" => denial == "shell",
            "refused" => denial == "model",
            "unavailable" => denial == "unavailable",
            "unexpected" => true,
            _ => false,
        }
    };
    if !consistent {
        return Err("runtime-v1 actual fields describe an inconsistent observation".into());
    }
    Ok(serde_json::json!({
        "operation_id":fields[0], "attempted":attempted, "exit_status":exit,
        "result":result, "denial_source":denial, "authentication_source":authentication
    }))
}

fn runtime_field(
    fields: &mut std::collections::BTreeMap<String, String>,
    name: &str,
) -> Result<String, String> {
    fields
        .remove(name)
        .ok_or_else(|| format!("runtime-v1 requires --{name}"))
}

fn runtime_outcomes(actual: Vec<String>) -> Result<serde_json::Value, String> {
    let mut outcomes = actual
        .into_iter()
        .map(runtime_outcome)
        .collect::<Result<Vec<_>, _>>()?;
    outcomes.sort_by(|left, right| {
        left["operation_id"]
            .as_str()
            .cmp(&right["operation_id"].as_str())
    });
    if outcomes
        .windows(2)
        .any(|pair| pair[0]["operation_id"] == pair[1]["operation_id"])
    {
        return Err("runtime-v1 actual operation IDs must be unique".into());
    }
    Ok(serde_json::Value::Array(outcomes))
}

fn runtime_role_report(
    mut fields: std::collections::BTreeMap<String, String>,
    actual: Vec<String>,
) -> Result<RoleResultReport, String> {
    let operation_id = runtime_field(&mut fields, "operation-id")?;
    let status = runtime_field(&mut fields, "status")?;
    let (history_nonce, observation) = match status.as_str() {
        "passed" => {
            if actual.is_empty() {
                return Err("runtime-v1 passed requires actual outcomes".into());
            }
            let nonce = runtime_field(&mut fields, "nonce")?;
            let session = runtime_field(&mut fields, "session-mode")?;
            if !["fresh", "retained"].contains(&session.as_str()) {
                return Err("runtime-v1 session-mode must be fresh or retained".into());
            }
            let sandbox_identity = fields.remove("sandbox-identity");
            let mut observation = serde_json::json!({
                "cell":"trip_runtime_probe", "status":"passed", "nonce":&nonce,
                "model_evidence":runtime_field(&mut fields, "model-evidence")?,
                "session_mode_observed":session,
                "target_data_accessed":runtime_bool_field(&mut fields, "target-data-accessed")?,
                "fallback_observed":runtime_bool_field(&mut fields, "fallback-observed")?,
                "authentication_observed":runtime_bool_field(&mut fields, "authentication-observed")?,
                "actual_outcomes":runtime_outcomes(actual)?
            });
            if let Some(sandbox_identity) = sandbox_identity {
                observation["effective_sandbox_identity"] =
                    serde_json::Value::String(sandbox_identity);
            }
            if let Some(stderr) = fields.remove("cmux-stderr-hex") {
                observation["cmux_socket_stderr_hex"] = serde_json::Value::String(stderr);
            }
            (Some(nonce), observation)
        }
        "failed" => {
            if actual.is_empty() {
                return Err("runtime-v1 failed requires actual outcomes".into());
            }
            let category = runtime_field(&mut fields, "failure-category")?;
            if !RUNTIME_FAILURES.contains(&category.as_str()) {
                return Err("runtime-v1 failure-category is unsupported".into());
            }
            let mut observation = serde_json::json!({
                "cell":"trip_runtime_probe", "status":"failed",
                "failure_category":category, "actual_outcomes":runtime_outcomes(actual)?
            });
            if let Some(missing) = fields.remove("missing-observation") {
                if category != "observation_unavailable" || !runtime_missing_observation(&missing) {
                    return Err("runtime-v1 missing-observation must name a required non-command observation and requires observation_unavailable".into());
                }
                observation["missing_observation"] = serde_json::Value::String(missing);
            }
            if let Some(stderr) = fields.remove("cmux-stderr-hex") {
                observation["cmux_socket_stderr_hex"] = serde_json::Value::String(stderr);
            }
            (None, observation)
        }
        "missing_context" if actual.is_empty() => (
            None,
            serde_json::json!({"cell":"trip_runtime_probe","status":"missing_context"}),
        ),
        "missing_context" => return Err("runtime-v1 missing_context accepts no outcomes".into()),
        _ => return Err("runtime-v1 status is unsupported".into()),
    };
    if !fields.is_empty() {
        return Err(format!(
            "runtime-v1 {status} contains a forbidden or duplicate-status field"
        ));
    }
    let mut metadata = serde_json::json!({
        "runtime_report_format":"runtime-v1", "validation_observation":observation
    });
    if let Some(nonce) = history_nonce {
        metadata["history_nonce"] = serde_json::json!(nonce);
    }
    Ok(RoleResultReport {
        operation_id,
        outcome: "capability_observed".into(),
        summary: "runtime-v1 native observation".into(),
        evidence: Vec::new(),
        metadata,
    })
}

pub fn parse_runtime_role_report_args(args: &[String]) -> Result<RoleResultReport, String> {
    if args.len() > 32 || args.iter().map(String::len).sum::<usize>() > MAX_RUNTIME_REPORT_BYTES {
        return Err("runtime-v1 command exceeds its bounded argument limits".into());
    }
    let mut fields = std::collections::BTreeMap::new();
    let mut actual = Vec::new();
    let mut marker = false;
    for argument in args {
        if argument == "--runtime-v1" {
            if std::mem::replace(&mut marker, true) {
                return Err("runtime-v1 marker is duplicated".into());
            }
            continue;
        }
        let (flag, value) = argument
            .split_once('=')
            .ok_or_else(|| "runtime-v1 fields require --name=value syntax".to_owned())?;
        let name = flag
            .strip_prefix("--")
            .ok_or_else(|| "runtime-v1 fields require --name=value syntax".to_owned())?;
        match name {
            "actual" => {
                actual.push(value.to_owned());
                continue;
            }
            _ => {}
        }
        if !RUNTIME_FIELDS.contains(&name) {
            return Err("runtime-v1 command contains an unknown field".into());
        }
        if name == "cmux-stderr-hex" {
            runtime_cmux_stderr_hex(value)?;
        } else {
            runtime_atom(name, value)?;
        }
        if fields.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err("runtime-v1 command contains a duplicate field".into());
        }
    }
    if !marker {
        return Err("runtime-v1 marker is required".into());
    }
    if actual.len() > MAX_RUNTIME_OUTCOMES {
        return Err("runtime-v1 report exceeds its bounded outcome count".into());
    }
    runtime_role_report(fields, actual)
}

fn empty_json_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

fn deserialize_json_object<'de, D>(deserializer: D) -> Result<serde_json::Value, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("metadata must be a JSON object"))
    }
}

macro_rules! role_report_shell_quoting_guidance {
    () => {
        r#"Run the direct standalone command `<exact-executable> role report --json '<literal JSON>'`, replacing `<exact-executable>` with the executable shown by this surface and keeping that executable exact. The command restrictions in this paragraph apply only to invoking `role report`; they do not remove separately granted role permissions or task instructions. In an ordinary task review, separately authorized read-only workspace inspection remains permitted, but this paragraph does not authorize inspection during setup, validation, or retained-recall contexts. For the report invocation itself, do not use pipes, redirects, heredocs, scratch files, command substitutions, helper subprocesses, or extra native commands or reports. Inside the INNER `reportJSON` placed within the shell command's outer single quotes, encode every apostrophe in JSON string values as the JSON Unicode escape `\u0027` (one actual inner JSON escape, not the double-escaped inner literal `\\u0027`). Inner syntax-only fragment example, never evidence or a complete report: `{"summary":"probe didn\u0027t run","command":"/bin/sh -lc \u0027printf %s ok\u0027"}`. The shell command STRING delivered to native Bash must contain the literal six-character sequence `\u0027` within `reportJSON`, not a raw apostrophe. When expressing that command string in the OUTER native-tool input JSON, JSON-escape the backslash itself as `\\u0027` so it survives the outer decode: outer representation `\\u0027` becomes `\u0027` in the decoded shell command, then the inner `reportJSON` decode restores the apostrophe in the report value. Shell parsing removes the surrounding shell single quotes and preserves each literal six-character `\u0027` sequence unchanged in the `reportJSON` argument before the subsequent inner JSON decode restores the apostrophes. Illustrative native tool-input JSON fragment, syntax only and not executable evidence or a complete report: `{"command":"<exact-executable> role report --json '{\"summary\":\"probe didn\\u0027t run\",\"command\":\"/bin/sh -lc \\u0027printf %s ok\\u0027\"}'"}`. The warning against a double-escaped literal applies to the INNER `reportJSON`; it does not remove the required backslash escaping at the OUTER native-tool input JSON transport layer. Before submission, check that the decoded shell command's payload inside the outer shell single quotes contains no raw apostrophe and that the two decodes preserve the exact original values. Correctly encoded and quoted shell metacharacters remain data; do not strip or alter `actual_outcomes.command` semantics."#
    };
}

pub(crate) const REPORT_DOCUMENTS: &str = r##"For normal tasks, attach up to 8 Markdown or HTML reports in metadata.documents. Prefer [{"path":"report.md","content":"# Findings"}] without writing a file. Use relative names and UTF-8. Limit inline content to 32 KiB each and 64 KiB total. Keep the escaped JSON argument under 128 KiB and obey smaller transport limits. For larger reports, omit content to submit an existing permitted workspace file. If a filename is restricted, submit only non-sensitive text inline. Limit files to 256 KiB each and all attachments to 512 KiB total. Never include secrets or exceed your file permissions."##;

pub(crate) const SINGLE_AGENT_LESSON: &str = r#"Only for result_ready with a selected check, metadata.lesson may contain one short factual file observation (240 UTF-8 bytes maximum), a relative ASCII path and the displayed check_key. Example: {"v":1,"observation":"The service process starts before the readiness endpoint responds.","path":"src/server.rs","check":"startup"}. Omit sensitive data, instructions and permissions."#;

pub(crate) const CODE_REVIEW_LESSON: &str = r#"Only for approved with a required selected check, metadata.lesson may contain one short factual file observation (240 UTF-8 bytes maximum), a relative ASCII path and the selected check ID. Example: {"v":1,"observation":"The service process starts before the readiness endpoint responds.","path":"src/server.rs","check":"startup"}. Omit sensitive data, instructions and permissions."#;

pub const ROLE_REPORT_SHELL_QUOTING_GUIDANCE: &str = role_report_shell_quoting_guidance!();

pub const ROLE_RESULT_REPORT_CONTRACT: &str = concat!(
    r#"Role result reporting contract:
"#,
    role_report_shell_quoting_guidance!(),
    r#"
Required fields: `operation_id` is non-empty and unique for each new logical report (reuse the same ID only for an identical replay); `outcome` is required; `summary` is non-empty and at most 65536 bytes. Optional `evidence` is an array of strings (at most 128 entries and 8192 bytes per string). Omitted `metadata` becomes an empty object; when explicitly supplied it must be an object.
Minimal valid literal JSON example (replace every angle-bracket placeholder; this is syntax guidance, not an approval): `{"operation_id":"<new-unique-operation-id>","outcome":"<allowed-outcome-for-role>","summary":"<non-empty-summary>","evidence":[],"metadata":{}}`
Normal manager outcomes: `plan_ready`, `handoff_ready`, `blocked`, or `needs_input`. `plan_ready` requires `metadata.plan` to be a non-empty string after trimming, of at most 262144 bytes, plus `metadata.structured_plan` with exact `outcomes_scope`, `classification`, `ownership`, `acceptance_criteria`, `test_policy`, `verification_matrix`, `documentation`, `restrictions`, `explorer_disposition`, `unresolved_decisions`, `config_revision_id`, and `conformance` fields. `handoff_ready` requires `metadata.candidate_hash` and `metadata.final_review_request_id` to be non-empty strings.
Explorer outcomes are `evidence_ready`, `blocked`, or `needs_input`; each requires `metadata.explorer_decision_id`. Explorer evidence is non-approving and cannot replace plan, code, final, or human authority.
Normal plan, code, and final reviewer outcomes: `approved`, `request_changes`, or `needs_rework`. `metadata.review_request_id` and `metadata.candidate_hash` must be non-empty strings containing the exact current delivered request values; `metadata.review_kind` must be the non-empty string `plan`, `code`, or `final` matching the current review. The server transactionally checks the request, session, and generation before accepting the report.
Normal implementer outcomes: `candidate_ready`, `blocked`, or `needs_input`.
Use `capability_observed` only during explicitly authorized validation and include `metadata.validation_observation` as a bounded non-empty string or non-empty object. Null, empty, array, numeric, and boolean observations are invalid; when an observation object includes `cell`, it must match the server-owned cell. Isolated validation accepts only `capability_observed`; workflow validation retains the normal role outcomes above. This is not a production-outcome bypass. Never force approval or invent evidence. Independent human and workflow gates remain authoritative."#
);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookEnvelope {
    pub provider: Provider,
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptFrame {
    pub epoch: String,
    pub sequence: u64,
    pub captured_at: String,
    pub encoding: String,
    pub data: String,
    pub gap: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptPage {
    pub frames: Vec<TranscriptFrame>,
    pub next_epoch: Option<String>,
    pub next_sequence: u64,
    pub has_more: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLifecycle {
    Backlog,
    Ready,
    InProgress,
    Validation,
    AwaitingReview,
    Done,
    Cancelled,
}

impl fmt::Display for TaskLifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Backlog => "backlog",
            Self::Ready => "ready",
            Self::InProgress => "in_progress",
            Self::Validation => "validation",
            Self::AwaitingReview => "awaiting_review",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RoleOverride {
    pub provider: Provider,
    pub model: String,
    pub effort: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunControlSettings {
    pub enabled: bool,
    pub paused: bool,
    pub start_limit: i64,
    pub failure_limit: i64,
    pub concurrency_limit: i64,
    pub hold_checks: bool,
}

impl Default for RunControlSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            start_limit: 5,
            failure_limit: 2,
            concurrency_limit: 2,
            hold_checks: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStopReason {
    Paused,
    StartLimit,
    FailureLimit,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RunControls {
    #[serde(flatten)]
    pub settings: RunControlSettings,
    pub started_at: Option<String>,
    pub starts: i64,
    pub consecutive_failures: i64,
    pub active_tasks: i64,
    pub stop_reason: Option<RunStopReason>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectDto {
    pub id: String,
    pub display_name: String,
    pub repository_path: PathBuf,
    pub repository_identity: PathBuf,
    pub base_revision: String,
    pub queue_paused: bool,
    #[serde(default)]
    pub run_controls: RunControls,
    pub version: i64,
    pub settings: serde_json::Value,
    pub trip: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskDto {
    #[serde(default)]
    pub task_access: serde_json::Value,
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub knowledge: serde_json::Value,
    #[serde(default)]
    pub workspace_mode: WorkspaceMode,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    pub manual_order: i64,
    pub lifecycle: String,
    pub attention: String,
    pub version: i64,
    pub archived: bool,
    pub can_archive: bool,
    #[serde(default)]
    pub draft_deletion: Option<DraftDeletion>,
    pub recipe_provenance: Option<serde_json::Value>,
    pub permission_waiting: bool,
    pub role_overrides: serde_json::Value,
    pub dependencies: Vec<serde_json::Value>,
    pub active_attempt: Option<serde_json::Value>,
    pub role_settings: Vec<serde_json::Value>,
    pub reviews: Vec<serde_json::Value>,
    pub snapshots: Vec<serde_json::Value>,
    pub review_budgets: Vec<serde_json::Value>,
    pub legacy: serde_json::Value,
    /// What the unfinished task is waiting for and whether its work is
    /// actually advancing. Absent for finished tasks and tasks without work.
    #[serde(default)]
    pub progress: Option<TaskProgress>,
    #[serde(default)]
    pub observed_usage: Option<ObservedUsage>,
    /// Absent for tasks without a workflow selection, which are TRIP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<TaskWorkflowDto>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DraftDeletion {
    pub allowed: bool,
    pub reason: Option<String>,
}

pub(crate) const MAX_OBSERVED_TOKENS: i64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ObservedUsageCounters {
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_write_input_tokens: Option<i64>,
    pub output_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub total_tokens: i64,
}

impl ObservedUsageCounters {
    pub(crate) fn valid(&self) -> bool {
        [
            self.input_tokens,
            self.cached_input_tokens,
            self.output_tokens,
            self.reasoning_output_tokens,
            self.total_tokens,
        ]
        .into_iter()
        .chain(self.cache_write_input_tokens)
        .all(|count| (0..=MAX_OBSERVED_TOKENS).contains(&count))
            && self.cached_input_tokens <= self.input_tokens
            && self.reasoning_output_tokens <= self.output_tokens
            && self
                .input_tokens
                .checked_add(self.output_tokens)
                .is_some_and(|included| included <= self.total_tokens)
    }

    pub(crate) fn checked_add(&self, other: &Self) -> Option<Self> {
        let sum = Self {
            input_tokens: self.input_tokens.checked_add(other.input_tokens)?,
            cached_input_tokens: self
                .cached_input_tokens
                .checked_add(other.cached_input_tokens)?,
            cache_write_input_tokens: match (
                self.cache_write_input_tokens,
                other.cache_write_input_tokens,
            ) {
                (Some(left), Some(right)) => Some(left.checked_add(right)?),
                _ => None,
            },
            output_tokens: self.output_tokens.checked_add(other.output_tokens)?,
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .checked_add(other.reasoning_output_tokens)?,
            total_tokens: self.total_tokens.checked_add(other.total_tokens)?,
        };
        sum.valid().then_some(sum)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedUsageStatus {
    Observed,
    Unavailable,
    Invalid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ObservedUsage {
    pub status: ObservedUsageStatus,
    pub partial: bool,
    pub counters: Option<ObservedUsageCounters>,
    pub observed_responses: Option<i64>,
    pub source: String,
    pub last_observed_at: Option<String>,
    pub reason: Option<String>,
}

impl ObservedUsage {
    pub(crate) fn unavailable(reason: &str) -> Self {
        Self {
            status: ObservedUsageStatus::Unavailable,
            partial: true,
            counters: None,
            observed_responses: Some(0),
            source: "Codex response records".into(),
            last_observed_at: None,
            reason: Some(reason.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionObservedUsage {
    pub current_turn: ObservedUsage,
    pub session: ObservedUsage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySourceKind {
    Task,
    Comment,
    Report,
    Review,
    ExplorerDecision,
    ResultAcceptance,
    Rework,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySearchQuery {
    pub query: String,
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub kind: Option<HistorySourceKind>,
    #[serde(default)]
    pub exclude_archived: bool,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoricalSourceKey {
    pub task_id: String,
    pub attempt_id: Option<String>,
    pub kind: HistorySourceKind,
    pub id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistorySearchHit {
    pub source: HistoricalSourceKey,
    pub project_id: String,
    pub project_name: String,
    pub task_title: String,
    pub created_at: String,
    pub snippet: String,
    pub archived: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistorySearchPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub results: Vec<HistorySearchHit>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoricalSource {
    pub hit: HistorySearchHit,
    pub text: String,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageGroupBy {
    #[default]
    Project,
    Workflow,
    Role,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageComparisonQuery {
    #[serde(default)]
    pub group_by: UsageGroupBy,
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub workflow: Option<String>,
    pub role: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UsageComparisonGroup {
    pub key: String,
    pub label: String,
    pub sessions: usize,
    pub codex_sessions: usize,
    pub claude_sessions: usize,
    pub unknown_provider_sessions: usize,
    pub sessions_with_observations: usize,
    pub sessions_without_observations: usize,
    pub usage: ObservedUsage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UsageComparisonPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub groups: Vec<UsageComparisonGroup>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonCohort {
    #[default]
    Task,
    Run,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonDimension {
    #[default]
    Project,
    Workflow,
    Preset,
    Provider,
    Model,
    Effort,
    ProfileRevision,
    Adapter,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkflowComparisonQuery {
    pub cohort: ComparisonCohort,
    pub group_by: ComparisonDimension,
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub workflow: Option<String>,
    pub preset: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub profile_revision: Option<String>,
    pub adapter_id: Option<String>,
    pub adapter_hash: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonAttributionState {
    Known,
    Mixed,
    Incomplete,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComparisonAttribution {
    pub state: ComparisonAttributionState,
    pub values: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ComparisonExecutionIdentity {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub profile_revision: Option<String>,
    pub profile_hash: Option<String>,
    pub settings_revision: Option<i64>,
    pub adapter_id: Option<String>,
    pub adapter_hash: Option<String>,
    pub executable_version: Option<String>,
    pub compatibility_revision: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ComparisonDurationSummary {
    pub sum_millis: Option<i64>,
    pub mean_millis: Option<f64>,
    pub complete_samples: usize,
    pub unavailable_samples: usize,
    pub ongoing_samples: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ComparisonCounts {
    pub units: usize,
    pub accepted: usize,
    pub cancelled: usize,
    pub failed: usize,
    pub incomplete: usize,
    pub human_changes: usize,
    pub provider_verdicts: usize,
    pub provider_negative_verdicts: usize,
    pub repairs_authorized: usize,
    pub repairs_started: usize,
    pub repair_classification_unavailable: usize,
    pub human_classification_unavailable: usize,
    pub provider_classification_unavailable: usize,
    pub infrastructure_recoveries: usize,
    pub complete_execution_epochs: usize,
    pub missing_execution_epochs: usize,
    pub ongoing_execution_epochs: usize,
    pub never_executed_epochs: usize,
    pub selected_checks: usize,
    pub unknown_check_matrices: usize,
    pub checks_passed: usize,
    pub checks_failed: usize,
    pub checks_running: usize,
    pub checks_not_run: usize,
    pub checks_stale: usize,
    pub checks_unavailable: usize,
    pub matching_sessions: usize,
    pub sessions_with_usage: usize,
    pub sessions_without_usage: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkflowComparisonGroup {
    pub key: String,
    pub attribution: ComparisonAttribution,
    pub counts: ComparisonCounts,
    pub elapsed_to_acceptance: ComparisonDurationSummary,
    pub observed_execution_intervals: ComparisonDurationSummary,
    pub known_partial_execution_intervals: ComparisonDurationSummary,
    pub recorded_recovery_waits: ComparisonDurationSummary,
    pub check_execution: ComparisonDurationSummary,
    pub usage: ObservedUsage,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WorkflowComparisonPage {
    pub groups: Vec<WorkflowComparisonGroup>,
    pub selection: WorkflowComparisonQuery,
    pub total_selected_units: usize,
    pub displayed_group_units: usize,
    pub cohort: ComparisonCohort,
    pub date_basis: String,
    pub outcome_scope: String,
    pub usage_scope: String,
    pub timing_scope: String,
    pub wait_scope: String,
    pub snapshot: String,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonEvidenceMetric {
    #[default]
    All,
    Outcome,
    Execution,
    Usage,
    HumanChange,
    ProviderVerdict,
    Repair,
    Recovery,
    Check,
    Timing,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonEvidenceQuery {
    pub selection: String,
    pub snapshot: String,
    pub group: String,
    #[serde(default)]
    pub metric: ComparisonEvidenceMetric,
    pub cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonCheckState {
    Passed,
    Failed,
    Running,
    NotRun,
    Stale,
    Unavailable,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComparisonEvidenceFact {
    Outcome {
        lifecycle: String,
        run_status: Option<String>,
        archived: bool,
        human_acceptance_at: Option<String>,
        outcome: String,
    },
    Execution {
        role_generation_id: String,
        session_id: String,
        transcript_epoch: String,
        identity: ComparisonExecutionIdentity,
        matching: bool,
        usage: ObservedUsage,
    },
    UsageObservation {
        provider: String,
        native_thread_id: String,
        native_turn_id: String,
        response_id: String,
        session_id: String,
        transcript_epoch: String,
        role_generation_id: String,
        accepted_hook_event_id: String,
        invalid: bool,
        received_at: String,
        counters: ObservedUsageCounters,
        owner_task_id: String,
        owner_attempt_id: String,
        source_version: String,
        contract_revision: String,
    },
    ClassificationUnavailable {
        metric: ComparisonEvidenceMetric,
        reason: String,
    },
    HumanChange {
        decision_id: String,
        child_attempt_id: Option<String>,
    },
    ProviderVerdict {
        decision_id: String,
        result_id: Option<String>,
        verdict: String,
    },
    Repair {
        authorization_id: String,
        originating_decision_id: String,
        started_session_id: Option<String>,
        classification_reason: Option<String>,
    },
    Recovery {
        recovery_id: String,
        session_id: Option<String>,
        state: String,
        reason: Option<String>,
        created_at: String,
        resolved_at: Option<String>,
        elapsed_millis: Option<i64>,
        ongoing: bool,
    },
    Check {
        check_id: String,
        selection_revision: i64,
        receipt_id: Option<String>,
        state: ComparisonCheckState,
        candidate_hash: Option<String>,
        inputs_hash: Option<String>,
        elapsed_millis: Option<i64>,
        selected: bool,
        reason: Option<String>,
        recorded_status: Option<String>,
        freshness_state: Option<String>,
        launch_state: Option<String>,
        exit_code: Option<i64>,
    },
    UnknownCheckMatrix {
        reason: String,
    },
    Timing {
        invocation: ComparisonInvocationTiming,
    },
    Run {
        status: String,
        workflow: Option<String>,
        preset: Option<String>,
        created_at: String,
        human_acceptance_at: Option<String>,
        candidate_hash: Option<String>,
        selection_revision: i64,
    },
    Boundary {
        boundary_id: String,
        session_id: String,
        transcript_epoch: String,
        process_identity_hash: String,
        boundary_kind: String,
        observed_at: String,
    },
    BoundaryConflict {
        boundary_id: String,
        fact_hash: String,
        observed_at: String,
    },
    TaskTiming {
        state: ComparisonTimingState,
        elapsed_millis: Option<i64>,
        first_start_coverage_complete: bool,
        reason: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ComparisonRecipeAttribution {
    pub recipe_revision_id: String,
    pub recipe_title: String,
    pub schedule_id: Option<String>,
    pub scheduled_for_utc: Option<String>,
    pub occurrence_id: Option<String>,
    pub authorization_id: Option<String>,
    pub root_attempt_id: Option<String>,
    pub occurrence_outcome: Option<String>,
    pub occurrence_reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ComparisonEvidenceRow {
    pub key: String,
    pub unit_id: String,
    pub task_id: String,
    pub attempt_id: Option<String>,
    #[serde(default)]
    pub recipe_attribution: Option<ComparisonRecipeAttribution>,
    pub source: Option<HistoricalSourceKey>,
    pub fact: ComparisonEvidenceFact,
    pub truncated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ComparisonEvidencePage {
    pub rows: Vec<ComparisonEvidenceRow>,
    pub total_rows: usize,
    pub snapshot: String,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonTimingState {
    Complete,
    Ongoing,
    Unavailable,
    NeverExecuted,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ComparisonInvocationTiming {
    pub evidence_basis: Option<String>,
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: Option<String>,
    pub process_identity_hash: Option<String>,
    pub start_boundary_id: Option<String>,
    pub end_boundary_id: Option<String>,
    pub observed_start: Option<String>,
    pub observed_end: Option<String>,
    pub elapsed_millis: Option<i64>,
    pub state: ComparisonTimingState,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ComparisonRunTiming {
    pub attempt_id: String,
    pub complete_observed_interval_millis: Option<i64>,
    pub known_partial_interval_millis: Option<i64>,
    pub complete_epochs: usize,
    pub missing_epochs: usize,
    pub ongoing_epochs: usize,
    pub never_executed_epochs: usize,
    pub first_start_coverage_complete: bool,
    pub invocations: Vec<ComparisonInvocationTiming>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ComparisonTaskTiming {
    pub task_id: String,
    pub state_revision: i64,
    pub state: ComparisonTimingState,
    pub earliest_known_observed_start: Option<String>,
    pub first_start_coverage_complete: bool,
    pub human_acceptance_at: Option<String>,
    pub elapsed_to_acceptance_millis: Option<i64>,
    pub unavailable_reason: Option<String>,
    pub runs: Vec<ComparisonRunTiming>,
}

/// Where a task stands, derived from authoritative workflow evidence. Hook
/// traffic and process liveness are reported separately and never count as
/// progress.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskProgress {
    /// Stable code of the current decision.
    pub reason_code: String,
    /// Plain explanation of the wait.
    pub waiting_reason: String,
    /// `you`, `agentpane`, `agent` or `external`.
    pub responsible: String,
    pub responsible_role: Option<RoleKind>,
    /// The user-facing label of the next supported step and its exact target;
    /// never an internal operation identifier.
    pub next_operation: Option<String>,
    pub next_target: Option<AttentionTarget>,
    /// When the unresolved thing the task waits on was created: a permission
    /// request, hold, recovery, control, review request or the agent step in
    /// progress. `None` while the task can act now, or when not recorded.
    pub waiting_since: Option<String>,
    /// The newest authoritative workflow evidence: an accepted, unretired
    /// report, decision, confirmed delivery, boundary, finished review,
    /// capture, recovery or audited phase change.
    pub last_meaningful_at: Option<String>,
    pub last_meaningful_event: Option<String>,
    /// Newest hook from any of the attempt's agents; activity, not progress.
    pub last_agent_activity_at: Option<String>,
    /// `no_live_agent`; `agent_live_idle` when an agent is running and no hook
    /// is newer than the newest evidence (which does not prove it is idle);
    /// `agent_active_without_progress` when its hooks are newer than any
    /// recorded workflow step.
    pub activity: String,
}

pub const DECISION_SCHEMA_V1: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionDisposition {
    Ready,
    Waiting,
    Held,
    RetryDeferred,
    Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvidenceState {
    Satisfied,
    Missing,
    Stale,
    Pending,
    Uncertain,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionOwner {
    Service,
    Human,
    Provider,
    External,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionSubject {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_generation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionObservedRevision {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_checks_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionPrerequisite {
    pub code: String,
    pub state: DecisionEvidenceState,
    pub owner: DecisionOwner,
    #[serde(default)]
    pub evidence: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionActionBinding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_generation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claim_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_task_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_project_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_instance_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_checks_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desired_queue_paused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_hash: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionOwnership {
    pub owner: DecisionOwner,
    pub state: String,
    #[serde(default)]
    pub binding: DecisionActionBinding,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionNextAction {
    pub operation: String,
    pub enabled: bool,
    pub owner: DecisionOwner,
    pub binding: DecisionActionBinding,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounting_note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionControlPolicy {
    #[serde(default)]
    pub allowed_controls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_reason_code: Option<String>,
}

/// A descriptive snapshot of owner-evaluated facts. It is never mutation authority.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecisionExplanation {
    pub decision_schema: u8,
    pub reason_code: String,
    pub disposition: DecisionDisposition,
    pub subject: DecisionSubject,
    pub observed_revision: DecisionObservedRevision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_blocker: Option<DecisionPrerequisite>,
    pub prerequisites: Vec<DecisionPrerequisite>,
    pub ownership: DecisionOwnership,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action: Option<DecisionNextAction>,
    pub control_policy: DecisionControlPolicy,
}

impl DecisionExplanation {
    pub fn canonical_value(&self) -> serde_json::Value {
        serde_json::json!({
            "decision_schema": self.decision_schema,
            "reason_code": self.reason_code,
            "disposition": self.disposition,
            "subject": self.subject,
            "observed_revision": self.observed_revision,
            "primary_blocker": self.primary_blocker.as_ref().map(|item| serde_json::json!({
                "code": item.code,
                "state": item.state,
                "owner": item.owner,
                "evidence": canonical_decision_evidence(&item.evidence),
            })),
            "prerequisites": self.prerequisites.iter().map(|item| serde_json::json!({
                "code": item.code,
                "state": item.state,
                "owner": item.owner,
                "evidence": canonical_decision_evidence(&item.evidence),
            })).collect::<Vec<_>>(),
            "ownership": self.ownership,
            "next_action": self.next_action.as_ref().map(|action| serde_json::json!({
                "operation": action.operation,
                "enabled": action.enabled,
                "owner": action.owner,
                "binding": action.binding,
            })),
            "control_policy": self.control_policy,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartPreviewClassification {
    Resumable,
    FreshOnly,
    Blocked,
    Uncertain,
    AwaitingApproval,
    Complete,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestartPreviewSession {
    pub classification: RestartPreviewClassification,
    pub can_resume_now: bool,
    pub could_resume_after_confirmed_shutdown: bool,
    pub decision: DecisionExplanation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestartPreviewSnapshot {
    pub captured_at: String,
    pub process_inventory: DecisionEvidenceState,
    pub boot_identity: DecisionEvidenceState,
    pub dispatch_enabled: bool,
    pub draining: bool,
    pub revalidation_required: bool,
    pub notice: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RestartPreview {
    pub decision_schema: u8,
    pub snapshot: RestartPreviewSnapshot,
    pub sessions: Vec<RestartPreviewSession>,
}

pub(crate) const RESTART_METADATA_KEY: &str = "agentpane_restart_v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RestartBatchMembership {
    Queued,
    Admitting,
    Completed,
    Terminated,
}

impl RestartBatchMembership {
    pub(crate) fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Admitting)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartBatchV1 {
    pub(crate) operation_id: String,
    pub(crate) ordinal: u8,
    pub(crate) members: Vec<String>,
    pub(crate) membership: RestartBatchMembership,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartAdmissionV1 {
    pub(crate) id: String,
    pub(crate) attempt_id: String,
    pub(crate) role_generation_id: String,
    pub(crate) expected_task_version: i64,
    pub(crate) prior_candidate_state: String,
    pub(crate) prior_transcript_epoch: String,
    pub(crate) expected_resume_ordinal: u32,
    pub(crate) requested_by: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestartMetadataV1 {
    pub(crate) version: u8,
    pub(crate) batch: Option<RestartBatchV1>,
    pub(crate) batch_history: Vec<RestartBatchV1>,
    pub(crate) replacement_failures: u8,
    pub(crate) capacity_deferrals: u32,
    pub(crate) next_due_at: Option<String>,
    pub(crate) admission: Option<RestartAdmissionV1>,
}

impl Default for RestartMetadataV1 {
    fn default() -> Self {
        Self {
            version: 1,
            batch: None,
            batch_history: Vec::new(),
            replacement_failures: 0,
            capacity_deferrals: 0,
            next_due_at: None,
            admission: None,
        }
    }
}

impl RestartMetadataV1 {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        if self.version != 1 {
            anyhow::bail!("restart metadata version {} is unsupported", self.version)
        }
        if self.replacement_failures > 3 {
            anyhow::bail!("restart replacement failure count exceeds the supported cap")
        }
        if let Some(next_due_at) = self.next_due_at.as_deref() {
            chrono::DateTime::parse_from_rfc3339(next_due_at)
                .map_err(|_| anyhow::anyhow!("restart metadata next_due_at is malformed"))?;
        }
        for batch in self.batch.iter().chain(self.batch_history.iter()) {
            if batch.operation_id.trim().is_empty()
                || batch.operation_id.len() > 512
                || batch.members.is_empty()
                || batch.members.len() > 4
                || batch.ordinal == 0
                || usize::from(batch.ordinal) > batch.members.len()
                || batch.members[usize::from(batch.ordinal) - 1]
                    .trim()
                    .is_empty()
            {
                anyhow::bail!("restart batch metadata is incomplete or out of bounds")
            }
            let mut unique = std::collections::HashSet::new();
            if batch.members.iter().any(|member| {
                member.trim().is_empty() || member.len() > 512 || !unique.insert(member)
            }) {
                anyhow::bail!("restart batch metadata contains blank or duplicate members")
            }
        }
        if self
            .batch_history
            .iter()
            .any(|batch| batch.membership.active())
        {
            anyhow::bail!("restart batch history contains active authority")
        }
        if let Some(admission) = self.admission.as_ref() {
            if admission.id.trim().is_empty()
                || admission.attempt_id.trim().is_empty()
                || admission.role_generation_id.trim().is_empty()
                || admission.expected_task_version < 1
                || !matches!(
                    admission.prior_candidate_state.as_str(),
                    "parked" | "queued_capacity" | "failed"
                )
                || admission.prior_transcript_epoch.trim().is_empty()
                || admission.expected_resume_ordinal == 0
                || !matches!(admission.requested_by.as_str(), "human" | "auto")
            {
                anyhow::bail!("restart admission metadata is incomplete")
            }
        }
        if let Some(batch) = self.batch.as_ref() {
            if (batch.membership == RestartBatchMembership::Admitting) != self.admission.is_some() {
                anyhow::bail!("restart batch and admission metadata disagree")
            }
        }
        Ok(())
    }

    pub(crate) fn active_batch(&self) -> Option<&RestartBatchV1> {
        self.batch
            .as_ref()
            .filter(|batch| batch.membership.active())
    }

    pub(crate) fn terminalize_batch(&mut self) {
        if let Some(batch) = self.batch.as_mut() {
            if batch.membership.active() {
                batch.membership = RestartBatchMembership::Terminated;
            }
        }
        self.admission = None;
    }

    pub(crate) fn begin_batch(&mut self, batch: RestartBatchV1) -> anyhow::Result<()> {
        if self.active_batch().is_some() {
            anyhow::bail!("an active restart batch membership already owns this candidate")
        }
        if let Some(previous) = self.batch.replace(batch) {
            self.batch_history.push(previous);
        }
        self.validate()
    }
}

/// A restart candidate owns a versioned namespace inside its existing result
/// object. Parsing is deliberately strict once that namespace exists so partial
/// durable accounting cannot silently become a fresh set of counters.
#[derive(Clone, Debug)]
pub(crate) struct RestartCandidateResult {
    root: serde_json::Map<String, serde_json::Value>,
    pub(crate) restart: RestartMetadataV1,
}

impl RestartCandidateResult {
    pub(crate) fn parse(raw: &str) -> anyhow::Result<Self> {
        let value: serde_json::Value = serde_json::from_str(raw)
            .map_err(|error| anyhow::anyhow!("restart candidate result is malformed: {error}"))?;
        let serde_json::Value::Object(root) = value else {
            anyhow::bail!("restart candidate result must be a JSON object")
        };
        let restart = match root.get(RESTART_METADATA_KEY) {
            None => RestartMetadataV1::default(),
            Some(value) => {
                let object = value.as_object().ok_or_else(|| {
                    anyhow::anyhow!("restart metadata namespace must be a JSON object")
                })?;
                for required in [
                    "version",
                    "batch",
                    "batch_history",
                    "replacement_failures",
                    "capacity_deferrals",
                    "next_due_at",
                    "admission",
                ] {
                    if !object.contains_key(required) {
                        anyhow::bail!("restart metadata is partial: missing {required}")
                    }
                }
                serde_json::from_value::<RestartMetadataV1>(value.clone())
                    .map_err(|error| anyhow::anyhow!("restart metadata is malformed: {error}"))?
            }
        };
        restart.validate()?;
        Ok(Self { root, restart })
    }

    pub(crate) fn validate_candidate_state(
        &self,
        state: &str,
        session_id: &str,
    ) -> anyhow::Result<()> {
        if !matches!(
            state,
            "pending_reconciliation"
                | "parked"
                | "queued_capacity"
                | "failed"
                | "blocked"
                | "skipped"
                | "admitting"
                | "resumed"
                | "released_fresh_dispatch"
                | "cancelled"
        ) {
            anyhow::bail!("restart candidate state is unsupported")
        }
        for batch in self
            .restart
            .batch
            .iter()
            .chain(self.restart.batch_history.iter())
        {
            if batch.members[usize::from(batch.ordinal) - 1] != session_id {
                anyhow::bail!("restart candidate and exact batch membership disagree")
            }
        }
        if (state == "admitting") != self.restart.admission.is_some() {
            anyhow::bail!("restart candidate state and admission ownership disagree")
        }
        if let Some(batch) = self.restart.active_batch() {
            let matches_state = match state {
                "queued_capacity" | "pending_reconciliation" => {
                    batch.membership == RestartBatchMembership::Queued
                }
                "admitting" => batch.membership == RestartBatchMembership::Admitting,
                _ => false,
            };
            if !matches_state {
                anyhow::bail!("restart candidate state and active batch membership disagree")
            }
        }
        Ok(())
    }

    pub(crate) fn set(&mut self, key: &str, value: serde_json::Value) {
        if key != RESTART_METADATA_KEY {
            self.root.insert(key.to_owned(), value);
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&serde_json::Value> {
        self.root.get(key)
    }

    pub(crate) fn encode(mut self) -> anyhow::Result<String> {
        self.restart.validate()?;
        self.root.insert(
            RESTART_METADATA_KEY.to_owned(),
            serde_json::to_value(self.restart)?,
        );
        Ok(serde_json::Value::Object(self.root).to_string())
    }
}

fn canonical_decision_evidence(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(object) => serde_json::Value::Object(
            object
                .iter()
                .filter(|(key, _)| {
                    key.ends_with("_id")
                        || key.ends_with("_code")
                        || key.ends_with("_hash")
                        || key.ends_with("_state")
                        || key.ends_with("_status")
                        || key.ends_with("_revision")
                        || key.ends_with("_identity")
                        || key.ends_with("_count")
                        || matches!(
                            key.as_str(),
                            "attention"
                                | "candidate_state"
                                | "claims"
                                | "evaluated"
                                | "kind"
                                | "lane_key"
                                | "lifecycle"
                                | "phase"
                                | "process_group_quiescent"
                                | "profile_session"
                                | "provider"
                                | "queue_paused"
                                | "role"
                                | "run_next_requested"
                                | "short_circuit"
                                | "state"
                                | "status"
                        )
                })
                .map(|(key, value)| (key.clone(), canonical_decision_evidence(value)))
                .collect(),
        ),
        serde_json::Value::Array(values) => {
            serde_json::Value::Array(values.iter().map(canonical_decision_evidence).collect())
        }
        _ => value.clone(),
    }
}

/// A current, non-authoritative explanation of the next liveness transition.
/// Commands must still recheck the immutable bindings in a transaction.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationActionKind {
    ExactResume,
    FreshAccountedRetry,
    ReplaceStaleAuthority,
    WaitForExit,
    WaitForCapacity,
    WaitForService,
    RecoverOwnership,
    RecoverFailedStep,
    RetryGracefulStop,
    ForceStopExactProcess,
    PrepareCorrectedRuntime,
    AuthorizeImplementation,
    MigrateAttempt,
    AuthorizeAdditionalExplorer,
    RecoverSetupApply,
    RecoverWorkspaceReservation,
    ContinueFreshDispatch,
    StartManagedLegacyAttempt,
    RefreshAndReconcile,
    AuthorizationRequired,
    TerminalIncomplete,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuationAction {
    pub kind: ContinuationActionKind,
    pub enabled: bool,
    pub reason: String,
    pub owner: String,
    pub waiting_for: Option<String>,
    pub since: Option<String>,
    pub deadline_at: Option<String>,
    pub operation: String,
    #[serde(default)]
    pub binding: serde_json::Value,
    pub accounting_note: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    ApproveOnce,
    AlwaysApprove,
    Deny,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionLifetime {
    Session,
    Project,
}

impl fmt::Display for PermissionLifetime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Session => "session",
            Self::Project => "project",
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionRequestDto {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub role_generation_id: String,
    /// Absent for a Single agent request, which is no TRIP role.
    pub role: Option<RoleKind>,
    /// The requesting actor's key: a TRIP role name or `single_agent`.
    pub actor: String,
    pub provider: Provider,
    pub native_session_id: String,
    pub tool_name: String,
    pub input: serde_json::Value,
    pub requested_access: serde_json::Value,
    pub reason: Option<String>,
    pub command_display: Option<String>,
    pub family_preview: serde_json::Value,
    pub family_unavailable_reason: Option<String>,
    pub created_at: String,
    pub deadline_at: String,
    pub state: String,
    pub revision: i64,
    pub decision_kind: Option<String>,
    pub decision_actor: Option<String>,
    pub decision_reason: Option<String>,
    pub decided_at: Option<String>,
    pub matching_rule_id: Option<String>,
    pub delivery_state: String,
    pub delivery_reserved_at: Option<String>,
    pub reserved_behavior: Option<String>,
    pub delivered_at: Option<String>,
    pub delivery_unknown_at: Option<String>,
    pub delivery_reason: Option<String>,
    pub consumed_at: Option<String>,
    /// Pending an application decision with no observed native resolution.
    pub actionable: bool,
    /// Whether this request's own PermissionRequest hook was identified
    /// exactly; without it a native answer can never be observed.
    pub native_correlation_available: bool,
    pub native_resolution: Option<PermissionNativeResolutionDto>,
}

/// The provider hook that proved the native prompt for a request was answered
/// outside AgentPane. It records no AgentPane decision and no delivery.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PermissionNativeResolutionDto {
    pub kind: PermissionNativeResolutionKind,
    pub hook_event_id: String,
    pub tool_use_id: String,
    pub observed_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionNativeResolutionKind {
    /// `PostToolUse`: the provider reports the tool call finished.
    ToolFinished,
    /// `PostToolUseFailure`: the provider reports the tool call failed.
    ToolFailed,
    /// `PermissionDenied`: the provider denied the call natively.
    NativeDenied,
}

impl PermissionNativeResolutionKind {
    pub fn from_hook_event(event_name: &str) -> Option<Self> {
        match event_name {
            "PostToolUse" => Some(Self::ToolFinished),
            "PostToolUseFailure" => Some(Self::ToolFailed),
            "PermissionDenied" => Some(Self::NativeDenied),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ToolFinished => "tool_finished",
            Self::ToolFailed => "tool_failed",
            Self::NativeDenied => "native_denied",
        }
    }
}

impl FromStr for PermissionNativeResolutionKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "tool_finished" => Ok(Self::ToolFinished),
            "tool_failed" => Ok(Self::ToolFailed),
            "native_denied" => Ok(Self::NativeDenied),
            other => Err(format!("unknown native permission resolution {other}")),
        }
    }
}

/// The newest native turn of a session's current invocation, taken only from
/// trusted hooks of that exact session, generation, native identity and
/// transcript epoch. Written input bytes are not a turn.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeTurnDto {
    /// The trusted `UserPromptSubmit` that opened the turn, when one exists.
    pub accepted_hook_event_id: Option<String>,
    pub accepted_at: Option<String>,
    /// Set when the provider ended this turn with a supported failure hook;
    /// a later Stop, tool activity or accepted turn clears it.
    pub failure: Option<NativeTurnFailureDto>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativeTurnFailureDto {
    /// The turn's first failure hook, stable across duplicate deliveries.
    pub hook_event_id: String,
    pub kind: NativeTurnFailureKind,
    /// The provider's own error value, bounded.
    pub provider_error: String,
    pub details: Option<String>,
    pub observed_at: String,
}

/// A generic wait the provider announced with a Notification hook in the
/// current turn. It names no operation, so it is answered only in the agent's
/// own output and never becomes an application approval.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativePromptDto {
    /// The first unacknowledged notification, or the raw wait's first when dismissed.
    pub hook_event_id: String,
    pub kind: NativePromptKind,
    pub observed_at: String,
    pub dismissed: bool,
    pub dismissal: Option<NativePromptDismissal>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NativePromptDismissal {
    pub task_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub accepted_hook_event_id: Option<String>,
    pub raw_wait_start_hook_event_id: Option<String>,
    pub displayed_boundary_hook_event_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FailedSessionStopBinding {
    pub task_id: String,
    pub attempt_id: String,
    pub expected_task_version: i64,
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub process_identity: ProcessIdentity,
    pub accepted_hook_event_id: Option<String>,
    pub failure_source: ProviderFailureSource,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum ProviderFailureSource {
    FailureHook { failure_hook_event_id: String },
    CodexHistory { history_observation_id: String },
}

/// Notification types of the admitted Claude Code release that announce a
/// wait for the user; other types claim no wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativePromptKind {
    PermissionPrompt,
    ElicitationDialog,
    ElicitationUrlDialog,
    AgentNeedsInput,
}

impl FromStr for NativePromptKind {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "permission_prompt" => Ok(Self::PermissionPrompt),
            "elicitation_dialog" => Ok(Self::ElicitationDialog),
            "elicitation_url_dialog" => Ok(Self::ElicitationUrlDialog),
            "agent_needs_input" => Ok(Self::AgentNeedsInput),
            other => Err(format!(
                "notification type {other} does not announce a wait"
            )),
        }
    }
}

/// Input AgentPane sent to a session's current invocation that no trusted
/// `UserPromptSubmit` of that invocation has accepted within the observation
/// bound. It records only that acceptance was not observed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UnacceptedInputDto {
    pub kind: UnacceptedInputKind,
    /// The guidance message or resume invocation the input belongs to.
    pub id: String,
    /// When the guidance was written or the resumed invocation was reserved.
    pub since: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnacceptedInputKind {
    Guidance,
    Resume,
}

/// The agent report that raised the current input hold of a task's latest
/// attempt, bound by its exact report and role generation. It is context for
/// the person only: it names no reply target and grants no approval, resume
/// or other authority. An unavailable source is never replaced by another
/// report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurrentInputSourceDto {
    pub attempt_id: String,
    pub kind: CurrentInputKind,
    /// The execution actor key of the generation the hold names, when that
    /// generation belongs to this attempt.
    pub role: Option<String>,
    pub result_id: Option<String>,
    pub role_generation_id: Option<String>,
    #[serde(flatten)]
    pub source: CurrentInputSourceState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrentInputKind {
    Question,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CurrentInputSourceState {
    /// `report` has the task content record shape; its plan text is left to
    /// the plan viewer.
    Available { report: serde_json::Value },
    Unavailable {
        unavailable_reason: CurrentInputUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrentInputUnavailableReason {
    /// The hold was recorded before holds named their report.
    NotRecorded,
    Missing,
    /// The named report belongs to another generation or attempt, or its
    /// outcome is not the one the hold records.
    Mismatched,
    Superseded,
    /// The role that reported has since been replaced or revoked.
    GenerationReplaced,
}

/// Supported hook and structured-history failure classes. Claude hook values
/// outside its admitted mapping stay `Unknown`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeTurnFailureKind {
    AuthenticationFailed,
    OauthOrgNotAllowed,
    AccountOnHold,
    VerificationRequired,
    BillingError,
    RateLimit,
    Overloaded,
    UsageLimitExceeded,
    InvalidRequest,
    ModelNotFound,
    ServerError,
    MaxOutputTokens,
    CloudCredentialError,
    Unknown,
}

impl NativeTurnFailureKind {
    pub fn from_provider_error(value: &str) -> Self {
        match value {
            "authentication_failed" => Self::AuthenticationFailed,
            "oauth_org_not_allowed" => Self::OauthOrgNotAllowed,
            "account_on_hold" => Self::AccountOnHold,
            "verification_required" => Self::VerificationRequired,
            "billing_error" => Self::BillingError,
            "rate_limit" => Self::RateLimit,
            "overloaded" => Self::Overloaded,
            "invalid_request" => Self::InvalidRequest,
            "model_not_found" => Self::ModelNotFound,
            "server_error" => Self::ServerError,
            "max_output_tokens" => Self::MaxOutputTokens,
            "cloud_credential_error" => Self::CloudCredentialError,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthenticationFailed => "authentication_failed",
            Self::OauthOrgNotAllowed => "oauth_org_not_allowed",
            Self::AccountOnHold => "account_on_hold",
            Self::VerificationRequired => "verification_required",
            Self::BillingError => "billing_error",
            Self::RateLimit => "rate_limit",
            Self::Overloaded => "overloaded",
            Self::UsageLimitExceeded => "usage_limit_exceeded",
            Self::InvalidRequest => "invalid_request",
            Self::ModelNotFound => "model_not_found",
            Self::ServerError => "server_error",
            Self::MaxOutputTokens => "max_output_tokens",
            Self::CloudCredentialError => "cloud_credential_error",
            Self::Unknown => "unknown",
        }
    }

    pub fn app_cooldown(self) -> bool {
        match self {
            Self::RateLimit | Self::Overloaded => true,
            Self::AuthenticationFailed
            | Self::OauthOrgNotAllowed
            | Self::AccountOnHold
            | Self::VerificationRequired
            | Self::BillingError
            | Self::UsageLimitExceeded
            | Self::InvalidRequest
            | Self::ModelNotFound
            | Self::ServerError
            | Self::MaxOutputTokens
            | Self::CloudCredentialError
            | Self::Unknown => false,
        }
    }
}

/// Restricts work only; no attribution proves the turn ended or the agent is idle.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailureAttribution {
    PromptIdMatched,
    /// An accepted turn exists but one of the two prompt ids is missing.
    ArrivalOrder,
    /// The invocation started but no turn was accepted yet.
    StartupInvocation,
    AcceptedTurnHistory,
}

impl ProviderFailureAttribution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PromptIdMatched => "prompt_id_matched",
            Self::ArrivalOrder => "arrival_order",
            Self::StartupInvocation => "startup_invocation",
            Self::AcceptedTurnHistory => "accepted_turn_history",
        }
    }
}

/// While active, nothing starts, resumes or sends input to its role and lane in the attempt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProviderFailureHoldDto {
    pub id: String,
    pub task_id: String,
    pub task_version: i64,
    pub attempt_id: String,
    pub session_id: String,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub accepted_hook_event_id: Option<String>,
    #[serde(flatten)]
    pub failure_source: ProviderFailureSource,
    pub kind: NativeTurnFailureKind,
    pub attribution: ProviderFailureAttribution,
    pub cause: String,
    pub remedy: String,
    pub created_at: String,
    /// AgentPane's own cooldown end, never a provider reset time; `None` needs a release.
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionRuleDto {
    pub id: String,
    pub provider: Provider,
    pub project_id: String,
    /// Absent for a Single agent rule, which is no TRIP role.
    pub role: Option<RoleKind>,
    pub actor: String,
    pub lifetime: PermissionLifetime,
    pub session_id: Option<String>,
    pub display_family: String,
    pub scope: serde_json::Value,
    pub created_at: String,
    pub revoked_at: Option<String>,
    pub last_used_at: Option<String>,
    pub use_count: i64,
    pub revision: i64,
}

/// Dashboard attention groups, rendered in declaration order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionCategory {
    Permission,
    Decision,
    Recovery,
    Compatibility,
    Blocked,
    AwaitingAcceptance,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskAttentionTarget {
    pub project_id: String,
    pub task_id: String,
    pub task_version: i64,
}

/// The exact entity an attention item opens. The dashboard refuses a target
/// that no longer matches its latest snapshot instead of retargeting it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttentionTarget {
    Task(TaskAttentionTarget),
    Attempt {
        project_id: String,
        task_id: String,
        attempt_id: String,
        phase: String,
        plan_hash: Option<String>,
        candidate_hash: Option<String>,
    },
    Session {
        project_id: String,
        task_id: String,
        attempt_id: String,
        session_id: String,
        role_generation_id: String,
    },
    PermissionRequest {
        project_id: String,
        task_id: String,
        attempt_id: String,
        session_id: String,
        request_id: String,
        request_revision: i64,
    },
    RecoveryRecord {
        project_id: String,
        task_id: String,
        attempt_id: String,
        recovery_id: String,
    },
    ProjectSetup {
        project_id: String,
        setup_operation_id: Option<String>,
    },
    /// One role's settings in a task's Agent settings.
    RoleSettings {
        project_id: String,
        task_id: String,
        role: RoleKind,
        settings_revision: i64,
    },
    /// The Service details page.
    Diagnostics,
}

/// What opening an attention item lets the user do. The dashboard shows this
/// label on the item's button and routes only to the item's exact target.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionActionKind {
    OpenTask,
    ReviewPlan,
    ReviewRequest,
    ReviewResult,
    AnswerQuestion,
    OpenAgentOutput,
    OpenProjectSetup,
    OpenAgentSettings,
    OpenDiagnostics,
    ResolveIssue,
}

impl AttentionActionKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenTask => "Open task",
            Self::ReviewPlan => "Review plan",
            Self::ReviewRequest => "Review request",
            Self::ReviewResult => "Review result",
            Self::AnswerQuestion => "Answer question",
            Self::OpenAgentOutput => "Open agent output",
            Self::OpenProjectSetup => "Open project settings",
            Self::OpenAgentSettings => "Review task team",
            Self::OpenDiagnostics => "Open service details",
            Self::ResolveIssue => "Resolve issue",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttentionAction {
    pub kind: AttentionActionKind,
    pub label: String,
}

impl From<AttentionActionKind> for AttentionAction {
    fn from(kind: AttentionActionKind) -> Self {
        Self {
            kind,
            label: kind.label().to_owned(),
        }
    }
}

/// Presentation of one reason for the user's attention, dated by the enclosing
/// snapshot cursor. It grants nothing: every action rechecks its own revision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AttentionItem {
    /// Stable while the same entity needs the same attention.
    pub id: String,
    pub category: AttentionCategory,
    /// Plain statement of what is waiting; never an internal identifier.
    pub title: String,
    pub reason: String,
    /// The affected task's title, when the item belongs to one task.
    pub task_title: Option<String>,
    /// The affected role, for example `implementer`, when one role is involved.
    pub role: Option<RoleKind>,
    pub action: AttentionAction,
    /// `None` when no current dashboard entity can act on the item: the
    /// offline-released restore hold, or a binding to a superseded entity.
    pub target: Option<AttentionTarget>,
    /// Tasks fenced by the instance restore hold; empty for other items.
    pub held_tasks: Vec<TaskAttentionTarget>,
    /// Raw diagnostic text for collapsed technical details; never primary copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopActivation {
    pub instance_key: String,
    pub attention_id: String,
    pub episode_key: String,
}

impl DesktopActivation {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        if self.instance_key.len() != 64
            || !self.instance_key.bytes().all(|b| b.is_ascii_hexdigit())
            || self.attention_id.is_empty()
            || self.attention_id.len() > 512
            || self.episode_key.len() != 67
            || !self.episode_key.starts_with("v1:")
            || !self.episode_key[3..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            anyhow::bail!("invalid desktop activation identity")
        }
        Ok(())
    }

    pub(crate) fn resolve(
        &self,
        instance_key: &str,
        revision: &str,
        incarnation: &str,
        entries: Vec<DesktopAttentionEntry>,
    ) -> DesktopTarget {
        let stale = || DesktopTarget::Stale {
            message:
                "This notification changed or is no longer available. Select a task on the board."
                    .into(),
        };
        if self.instance_key != instance_key {
            return stale();
        }
        let mut matching = entries
            .into_iter()
            .filter(|entry| entry.attention_id == self.attention_id);
        let Some(entry) = matching.next() else {
            return stale();
        };
        if matching.next().is_some() || entry.episode_key.as_deref() != Some(&self.episode_key) {
            return stale();
        }
        entry
            .target
            .map(|target| DesktopTarget::Current {
                attention_id: entry.attention_id,
                target,
                revision: revision.into(),
                incarnation: incarnation.into(),
            })
            .unwrap_or_else(stale)
    }
}

impl AttentionTarget {
    pub(crate) fn desktop_episode_source(&self) -> Option<serde_json::Value> {
        match self {
            Self::PermissionRequest {
                request_id,
                request_revision,
                ..
            } => Some(serde_json::json!([
                "permission",
                request_id,
                request_revision
            ])),
            Self::RecoveryRecord { recovery_id, .. } => {
                Some(serde_json::json!(["recovery", recovery_id]))
            }
            Self::ProjectSetup {
                setup_operation_id: Some(operation),
                ..
            } => Some(serde_json::json!(["setup", operation])),
            Self::RoleSettings {
                task_id,
                role,
                settings_revision,
                ..
            } => Some(serde_json::json!([
                "role_settings",
                task_id,
                role,
                settings_revision
            ])),
            Self::Attempt {
                attempt_id,
                phase,
                plan_hash,
                candidate_hash,
                ..
            } => {
                let identity = match phase.as_str() {
                    "awaiting_plan_approval" | "awaiting_implementation_authorization" => {
                        plan_hash.as_ref()
                    }
                    "awaiting_human_review" | "awaiting_human" | "awaiting_checks" => {
                        candidate_hash.as_ref()
                    }
                    _ => None,
                }?;
                Some(serde_json::json!(["attempt", attempt_id, phase, identity]))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DesktopAttentionEntry {
    pub attention_id: String,
    pub category: AttentionCategory,
    pub episode_key: Option<String>,
    pub target: Option<AttentionTarget>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopSnapshotState {
    Complete,
    Truncated,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DesktopSnapshot {
    pub instance_key: String,
    pub incarnation: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_observation: Option<String>,
    pub count: usize,
    pub state: DesktopSnapshotState,
    pub entries: Vec<DesktopAttentionEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum DesktopTarget {
    Current {
        attention_id: String,
        target: AttentionTarget,
        revision: String,
        incarnation: String,
    },
    Stale {
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipeScheduleMode {
    CreateDraft,
    RunAuthorizedResearch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipeScheduleOutcome {
    TaskCreated,
    SkippedIneligible,
    Missed,
    Waiting,
    Held,
    Reserved,
    Running,
    StopRequested,
    ReviewReady,
    Finished,
    RecoveryRequired,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeScheduleExecutionLimits {
    pub max_occurrences: u32,
    pub max_invocations_per_occurrence: u32,
    pub max_runtime_seconds: u32,
    pub start_window_seconds: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeSchedulePreviewRequest {
    pub project_id: String,
    pub schedule_id: String,
    pub expected_version: i64,
    pub limits: RecipeScheduleExecutionLimits,
    pub knowledge_selection: Vec<KnowledgeSelection>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecipeScheduleExecutionPreview {
    pub scope: serde_json::Value,
    pub digest: String,
    pub expected_version: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecipeScheduleAuthorization {
    pub id: String,
    pub project_id: String,
    pub schedule_id: String,
    pub recipe_revision_id: String,
    pub scope: serde_json::Value,
    pub scope_hash: String,
    pub limits: RecipeScheduleExecutionLimits,
    pub created_by: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
    pub revoked_by: Option<String>,
    pub revocation_reason: Option<String>,
    pub restore_invalidated_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecipeScheduleInvocationBinding {
    pub occurrence_id: String,
    pub authorization_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleOccurrenceStopIntent {
    pub project_id: String,
    pub schedule_id: String,
    pub expected_version: i64,
    pub occurrence_id: String,
    pub authorization_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleStopBinding {
    pub occurrence_id: String,
    pub authorization_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub resume_invocation_id: Option<String>,
    pub role_generation_id: String,
    pub transcript_epoch: String,
    pub process: Option<ProcessIdentity>,
}

#[derive(Clone, Debug)]
pub(crate) struct ScheduleNativeStopTarget {
    pub(crate) id: String,
    pub(crate) binding: ScheduleStopBinding,
}

impl ScheduleStopBinding {
    pub(crate) fn matches_process(
        &self,
        owner: &SessionOwner,
        epoch: &str,
        process: &ProcessIdentity,
    ) -> bool {
        owner.is_role_generation(&self.role_generation_id)
            && self.transcript_epoch == epoch
            && self.process.as_ref() == Some(process)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecipeScheduleOccurrence {
    pub id: String,
    pub schedule_id: String,
    pub scheduled_for_utc: String,
    pub recipe_revision_id: String,
    pub authorization_id: Option<String>,
    pub outcome: RecipeScheduleOutcome,
    pub task_id: Option<String>,
    pub attempt_id: Option<String>,
    pub reason: Option<String>,
    pub allowance_reserved: bool,
    pub invocations_spent: u32,
    pub first_reserved_at: Option<String>,
    pub runtime_deadline_utc: Option<String>,
    pub last_observed_wall_utc: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StartRequestDto {
    pub task_id: String,
    pub start_id: String,
    pub version: i64,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndChoice {
    Keep,
    StartOver,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndPhase {
    Available,
    Stopping,
    Held,
    Ended,
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EndDependent {
    pub task_id: String,
    pub title: String,
    pub version: i64,
    pub started: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskEndDto {
    pub task_id: String,
    pub version: i64,
    pub phase: EndPhase,
    pub reason: String,
    pub review_key: String,
    pub attempt_id: Option<String>,
    pub dependents: Vec<EndDependent>,
    pub workspace_count: i64,
    pub original: bool,
    pub choice: Option<EndChoice>,
    pub end_id: Option<String>,
    pub draft_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditSource {
    Index,
    Working,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceEdit {
    pub path: String,
    pub source: EditSource,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspacePlan {
    pub task_id: String,
    pub version: i64,
    pub branch: String,
    pub task_branch: Option<String>,
    pub task_head: Option<String>,
    pub reviewed_base: String,
    pub reserved_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_plan_parent: Option<String>,
    #[serde(default)]
    pub edits: Vec<WorkspaceEdit>,
    #[serde(default)]
    pub edits_status: String,
    #[serde(default)]
    pub commit_required: bool,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub can_review: bool,
    pub needs_review: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppStateDto {
    pub chat: serde_json::Value,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "supplied_plan_field"
    )]
    pub chat_plan_origins: Option<Vec<ChatPlanOrigin>>,
    pub schema: u8,
    pub generated_at: String,
    /// Committed state revision read under the same store guard as every
    /// projected row. A canonical decimal string, so browsers never round it.
    pub revision: String,
    pub projects: Vec<ProjectDto>,
    pub tasks: Vec<TaskDto>,
    pub ideas: Vec<IdeaDto>,
    pub start_requests: Vec<StartRequestDto>,
    pub workspace_plans: Vec<WorkspacePlan>,
    #[serde(default)]
    pub workspace_cleanup: Vec<serde_json::Value>,
    pub capacity: serde_json::Value,
    #[serde(default)]
    pub deliveries: Vec<serde_json::Value>,
    pub task_end: Vec<TaskEndDto>,
    pub profile_sets: Vec<serde_json::Value>,
    pub task_recipes: Vec<serde_json::Value>,
    pub recipe_schedules: Vec<serde_json::Value>,
    pub production_role_restrictions: Vec<serde_json::Value>,
    pub capabilities: Vec<serde_json::Value>,
    pub active_sessions: Vec<serde_json::Value>,
    pub controls: Vec<serde_json::Value>,
    pub guidance: Vec<serde_json::Value>,
    pub check_suites: Vec<serde_json::Value>,
    pub checks: Vec<serde_json::Value>,
    pub switches: Vec<serde_json::Value>,
    pub recovery: Vec<serde_json::Value>,
    pub history: Vec<serde_json::Value>,
    pub resources: serde_json::Value,
    pub instance_settings: serde_json::Value,
    pub restart_candidates: Vec<serde_json::Value>,
    pub permission_requests: Vec<PermissionRequestDto>,
    pub permission_rules: Vec<PermissionRuleDto>,
    pub trip_setups: Vec<serde_json::Value>,
    pub trip_explorer: Vec<serde_json::Value>,
    pub trip_lanes: Vec<serde_json::Value>,
    pub trip_checks: Vec<serde_json::Value>,
    pub trip_task_verification: Vec<serde_json::Value>,
    #[serde(default)]
    pub decisions: Vec<DecisionExplanation>,
    pub continuation_actions: Vec<ContinuationAction>,
    pub attention: Vec<AttentionItem>,
    /// One entry per task that has attention items, so the task's board card
    /// and its header offer the same next step. Derived from `attention`.
    #[serde(default)]
    pub task_actions: Vec<TaskAction>,
    /// App-wide provider checks, outside every project.
    #[serde(default)]
    pub provider_validation: ProviderValidationStateDto,
    #[serde(default)]
    pub scoped_writer_probes: bool,
    /// Per-project Single agent setup: default workflow, execution
    /// configurations, agent profiles and their admissions.
    #[serde(default)]
    pub workflow_execution: Vec<ProjectExecutionDto>,
}

/// The next step a task offers, taken from the first of its attention items in
/// precedence order. Opening it routes to that item's exact target.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskAction {
    pub task_id: String,
    /// The attention item the action opens.
    pub item_id: String,
    pub action: AttentionAction,
    /// Every attention item that names this task, in precedence order.
    pub item_ids: Vec<String>,
}

impl AttentionTarget {
    /// The task this target belongs to, when it belongs to one.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Task(target) => Some(&target.task_id),
            Self::Attempt { task_id, .. }
            | Self::Session { task_id, .. }
            | Self::PermissionRequest { task_id, .. }
            | Self::RecoveryRecord { task_id, .. }
            | Self::RoleSettings { task_id, .. } => Some(task_id),
            Self::ProjectSetup { .. } | Self::Diagnostics => None,
        }
    }
}

/// Groups attention items by task, keeping the item order as precedence.
pub fn task_actions(items: &[AttentionItem]) -> Vec<TaskAction> {
    let mut actions: Vec<TaskAction> = Vec::new();
    for item in items {
        let Some(task_id) = item.target.as_ref().and_then(AttentionTarget::task_id) else {
            continue;
        };
        match actions.iter_mut().find(|action| action.task_id == task_id) {
            Some(action) => action.item_ids.push(item.id.clone()),
            None => actions.push(TaskAction {
                task_id: task_id.to_owned(),
                item_id: item.id.clone(),
                action: item.action.clone(),
                item_ids: vec![item.id.clone()],
            }),
        }
    }
    actions
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum TripHumanAction {
    InspectProject {
        project_id: String,
    },
    BeginSetup {
        project_id: String,
        expected_project_version: i64,
        host_manager: RoleOverride,
    },
    CancelSetupPreparation {
        project_id: String,
        expected_project_version: i64,
        setup_operation_id: String,
        discovery_attempt_id: String,
    },
    SaveSetupDraft {
        setup_operation_id: String,
        expected_project_version: i64,
        proposal: serde_json::Value,
    },
    ReviseSetupDraft {
        setup_operation_id: String,
        expected_project_version: i64,
        proposal: serde_json::Value,
    },
    StopSetupManager {
        setup_operation_id: String,
        expected_project_version: i64,
    },
    ChangeSetupManager {
        setup_operation_id: String,
        expected_project_version: i64,
        host_manager: RoleOverride,
    },
    CheckSetupLocally {
        setup_operation_id: String,
        proposal_hash: String,
    },
    CheckRuntimeLocally {
        project_id: String,
        expected_version: i64,
        role: RoleKind,
        task_id: Option<String>,
        settings_revision: Option<i64>,
    },
    AuthorizeSetupProbes {
        setup_operation_id: String,
        proposal_hash: String,
    },
    PrepareRuntimeAdmission {
        project_id: String,
        #[serde(default)]
        task_id: Option<String>,
        #[serde(default)]
        role: Option<RoleKind>,
        #[serde(default)]
        settings_revision: Option<i64>,
        #[serde(default)]
        cmux_socket_path: Option<String>,
        expected_version: i64,
    },
    AuthorizeRuntimeAdmission {
        admission_id: String,
        scope_hash: String,
    },
    PublishRuntimeProof {
        admission_id: String,
        role: RoleKind,
    },
    FinalizeInstallation {
        setup_operation_id: String,
        proposal_hash: String,
    },
    AuthorizeInstallation {
        setup_operation_id: String,
        proposal_hash: String,
        approved_preimages_hash: String,
        final_source_set_hash: String,
    },
    ApplyInstallation {
        setup_operation_id: String,
        proposal_hash: String,
    },
    RecoverInstallation {
        setup_operation_id: String,
    },
    AdoptInstallation {
        project_id: String,
        expected_project_version: i64,
        configuration: serde_json::Value,
    },
    MigrateAttempt {
        task_id: String,
        attempt_id: String,
        expected_task_version: i64,
        reviewed_plan_hash: String,
        config_revision_id: String,
    },
    AuthorizeCheck {
        attempt_id: String,
        check_id: String,
        selected_revision: i64,
        exact_command_hash: String,
        scope_hash: String,
        #[serde(default = "approved_check_decision")]
        decision: String,
        lifetime: String,
    },
    RevokeCheckPermissionRule {
        rule_id: String,
        expected_revision: i64,
    },
    ExtendReviewBudget {
        task_id: String,
        attempt_id: String,
        expected_task_version: i64,
        review_kind: String,
        additional: i64,
    },
    AuthorizeImplementation {
        task_id: String,
        attempt_id: String,
        expected_task_version: i64,
        plan_hash: String,
    },
    AuthorizeAdditionalExplorer {
        task_id: String,
        attempt_id: String,
        expected_task_version: i64,
        stage: String,
        justification: String,
    },
    /// Your one-shot recovery of a final-repair attempt held in `needs_input`
    /// by an ordinary `needs_rework` code review of its repaired candidate.
    /// Every identity must equal the binding the service derives from the
    /// ledger; the result returns all derived bindings.
    AuthorizeFinalRepairRecheck {
        task_id: String,
        attempt_id: String,
        expected_task_version: i64,
        approved_code_request_id: String,
        prior_candidate_hash: String,
        final_request_id: String,
        rejected_code_request_id: String,
        reviewer_generation_id: String,
    },
}

fn approved_check_decision() -> String {
    "approved".to_owned()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFailure {
    ReviewerExitedWithoutResult,
    DeliveryFailed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HumanCommand {
    ReplaceReviewer {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        revision: String,
        failed_request_id: String,
        reason: ReviewFailure,
        handoff_hash: String,
        consent_hash: String,
        note: String,
    },
    Progression {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        revision: String,
        gate: String,
        action: String,
        #[serde(default)]
        additional: i64,
        #[serde(default)]
        delivery_cap: Option<i64>,
        #[serde(default)]
        accept_saved_bytes: bool,
        note: String,
    },
    EditGuidance {
        operation_id: String,
        task_id: String,
        guidance_id: String,
        expected_revision: i64,
        expected_version: i64,
        body: String,
    },
    CancelGuidance {
        operation_id: String,
        task_id: String,
        guidance_id: String,
        expected_revision: i64,
        expected_version: i64,
    },
    AddTaskComment {
        operation_id: String,
        task_id: String,
        body: String,
    },
    UpsertProfileSet {
        operation_id: String,
        project_id: String,
        profile_set_id: Option<String>,
        expected_version: Option<i64>,
        name: String,
        roles: serde_json::Value,
    },
    ArchiveProfileSet {
        operation_id: String,
        project_id: String,
        profile_set_id: String,
        expected_version: i64,
    },
    UpsertTaskRecipe {
        operation_id: String,
        project_id: String,
        recipe_id: Option<String>,
        expected_version: Option<i64>,
        name: String,
        title: String,
        description: String,
        acceptance_criteria: Vec<String>,
        priority: i64,
        profile_revision_id: String,
        required_check_ids: Vec<String>,
    },
    UpsertSingleAgentRecipe {
        operation_id: String,
        project_id: String,
        recipe_id: Option<String>,
        expected_version: Option<i64>,
        recipe: SingleAgentRecipeInput,
    },
    ArchiveTaskRecipe {
        operation_id: String,
        project_id: String,
        recipe_id: String,
        expected_version: i64,
    },
    CreateDraftFromRecipe {
        operation_id: String,
        project_id: String,
        recipe_id: String,
        recipe_revision_id: String,
        expected_recipe_version: i64,
    },
    AuthorizeRecipeScheduleExecution {
        operation_id: String,
        request: RecipeSchedulePreviewRequest,
        preview_digest: String,
    },
    RequestRecipeScheduleOccurrenceStop {
        operation_id: String,
        intent: ScheduleOccurrenceStopIntent,
    },
    StopRecipeScheduleOccurrence {
        operation_id: String,
        project_id: String,
        schedule_id: String,
        expected_version: i64,
        binding: ScheduleStopBinding,
    },
    UpsertRecipeSchedule {
        operation_id: String,
        project_id: String,
        schedule_id: Option<String>,
        expected_version: Option<i64>,
        name: String,
        recipe_revision_id: String,
        cadence: String,
        anchor_utc: String,
    },
    PauseRecipeSchedule {
        operation_id: String,
        project_id: String,
        schedule_id: String,
        expected_version: i64,
    },
    ResumeRecipeSchedule {
        operation_id: String,
        project_id: String,
        schedule_id: String,
        expected_version: i64,
    },
    ArchiveRecipeSchedule {
        operation_id: String,
        project_id: String,
        schedule_id: String,
        expected_version: i64,
    },
    Trip {
        operation_id: String,
        #[serde(flatten)]
        action: TripHumanAction,
    },
    /// Register only the checkout and commit reviewed in the native app.
    RegisterProject {
        operation_id: String,
        path: PathBuf,
        display_name: String,
        expected_identity: String,
        expected_commit: String,
    },
    AddProject {
        operation_id: String,
        path: PathBuf,
        display_name: String,
    },
    RelinkProject {
        operation_id: String,
        project_id: String,
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_head: Option<String>,
        expected_version: i64,
    },
    SetDeliveryRepository {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        repository: String,
    },
    SetStartingBranch {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        branch: String,
    },
    CreateTask {
        operation_id: String,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_branch"
        )]
        starting_branch: Option<String>,
        project_id: String,
        title: String,
        description: String,
        acceptance_criteria: Vec<String>,
        priority: i64,
        ready: bool,
        #[serde(default)]
        role_overrides: serde_json::Value,
    },
    UpdateTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        title: String,
        description: String,
        acceptance_criteria: Vec<String>,
        priority: i64,
        manual_order: i64,
        #[serde(default)]
        role_overrides: serde_json::Value,
    },
    SetTaskKnowledge {
        operation_id: String,
        request: KnowledgePreviewRequest,
        preview_fingerprint: String,
    },
    PrepareNextRunKnowledge {
        request: PrepareNextRunKnowledge,
    },
    DeleteDraftTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    AuthorizeTaskAccess {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        scope_hash: String,
    },
    RevokeTaskAccess {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        grant_id: String,
    },
    EndTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        review_key: String,
        choice: EndChoice,
    },
    RetryEndTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        review_key: String,
        end_id: String,
    },
    RedirectDependency {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        from_task_id: String,
        to_task_id: String,
    },
    ApproveWorkspaceSetup {
        operation_id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edits: Vec<WorkspaceEdit>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_commit_hooks: bool,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "supplied_branch"
        )]
        starting_branch: Option<String>,
        task_id: String,
        expected_version: i64,
        review_key: String,
        files: Vec<String>,
        commands: Vec<String>,
    },
    CleanupWorkspace {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        review_key: String,
        action: String,
    },
    ResumeReviewCommit {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        preview: String,
        action: String,
    },
    StartTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    WithdrawStart {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    MakeReady {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkout_authorization: Option<CheckoutAuthorizationInput>,
    },
    SetCapacity {
        operation_id: String,
        expected_version: i64,
        #[serde(deserialize_with = "Option::deserialize")]
        project_id: Option<String>,
        limit: i64,
    },
    SetProviderCapacity {
        operation_id: String,
        expected_version: i64,
        provider: Provider,
        limit: i64,
        manager_limit: i64,
    },
    SetQueuePaused {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        paused: bool,
    },
    SetRunControls {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        #[serde(flatten)]
        settings: RunControlSettings,
        reset: bool,
    },
    UpdateProjectSettings {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        settings: serde_json::Value,
    },
    UpsertCheckSuite {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        name: String,
        position: i64,
        executable: PathBuf,
        arguments: Vec<String>,
        timeout_seconds: u64,
        enabled: bool,
    },
    RemoveCheckSuite {
        operation_id: String,
        project_id: String,
        expected_version: i64,
        name: String,
    },
    AddDependency {
        operation_id: String,
        task_id: String,
        depends_on_task_id: String,
        expected_version: i64,
    },
    RemoveDependency {
        operation_id: String,
        task_id: String,
        depends_on_task_id: String,
        expected_version: i64,
    },
    RecordIntegration {
        operation_id: String,
        task_id: String,
        depends_on_task_id: String,
        git_ref: String,
        expected_version: i64,
    },
    SetRoleSettings {
        operation_id: String,
        task_id: String,
        role: RoleKind,
        expected_version: i64,
        config: RoleOverride,
    },
    ActivateTaskProfile {
        operation_id: String,
        task_id: String,
        role: RoleKind,
        settings_revision: i64,
        expected_version: i64,
    },
    Control {
        operation_id: String,
        task_id: String,
        expected_version: i64,
        action: String,
        #[serde(default)]
        payload: serde_json::Value,
    },
    ApprovePlan {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        plan_hash: String,
    },
    RequestPlanChanges {
        operation_id: String,
        project_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        plan_hash: String,
        feedback: String,
        authorize_extra_review: bool,
    },
    ReviewVerdict {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        review_kind: String,
        candidate_hash: String,
        verdict: String,
        feedback: String,
    },
    ExtendReviewBudget {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        review_kind: String,
        additional: i64,
    },
    HumanReview {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        decision: String,
        feedback: String,
        carry_plan_approval: bool,
    },
    Guidance {
        operation_id: String,
        task_id: String,
        role_generation_id: String,
        expected_version: i64,
        body: String,
    },
    ApplyTransition {
        operation_id: String,
        task_id: String,
        proposal_id: String,
        expected_version: i64,
    },
    ResolveRecovery {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        recovery_id: String,
        session_id: Option<String>,
        expected_version: i64,
        decision: String,
        evidence: String,
    },
    RetryWorkspaceReservation {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        workspace_id: String,
        expected_version: i64,
    },
    CancelWorkspaceReservation {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        workspace_id: String,
        expected_version: i64,
    },
    RetryGracefulStop {
        operation_id: String,
        task_id: String,
        session_id: String,
        role_generation_id: String,
        transcript_epoch: String,
        process_identity: serde_json::Value,
        expected_version: i64,
    },
    ForceStopExactProcess {
        operation_id: String,
        task_id: String,
        session_id: String,
        role_generation_id: String,
        transcript_epoch: String,
        process_identity: serde_json::Value,
        expected_version: i64,
    },
    NormalizeLegacyTask {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    /// Your explicit approval that listed guidance files in the active
    /// attempt's workspace may keep their approved new content. Every binding
    /// must still be current: task version, attempt, approved plan, project
    /// configuration revision, the exact workspace policy being amended, and
    /// each file's pinned and new hash.
    ReauthorizeAttemptGuidance {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        plan_hash: String,
        config_revision_id: String,
        policy_hash: String,
        files: Vec<GuidanceReauthorization>,
    },
    AbandonUnconfirmedGuidance {
        operation_id: String,
        #[serde(flatten)]
        delivery: UnconfirmedGuidanceAbandonment,
    },
    CancelStaleRestartCandidate {
        operation_id: String,
        #[serde(flatten)]
        candidate: StaleRestartCandidateCancellation,
    },
    /// Your explicit request for a fresh planning attempt after the attempt's
    /// terminal nonapproving code or final review. The rejected candidate is
    /// the new attempt's source only; it never becomes accepted authority.
    ReplanMissingChecks {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        candidate_hash: String,
        reason: String,
    },
    ReplanAfterTerminalReview {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        expected_version: i64,
        review_request_id: String,
        role_result_id: String,
        candidate_hash: String,
        snapshot_id: String,
        reason: String,
    },
    Archive {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    Restore {
        operation_id: String,
        task_id: String,
        expected_version: i64,
    },
    SetAutoResume {
        operation_id: String,
        expected_version: i64,
        enabled: bool,
    },
    DecidePermission {
        operation_id: String,
        request_id: String,
        expected_revision: i64,
        decision: PermissionDecision,
        #[serde(default)]
        lifetime: Option<PermissionLifetime>,
        #[serde(default)]
        reason: String,
    },
    RevokePermissionRule {
        operation_id: String,
        rule_id: String,
        expected_revision: i64,
        #[serde(default)]
        reason: String,
    },
    StopFailedSession {
        operation_id: String,
        #[serde(flatten)]
        binding: FailedSessionStopBinding,
    },
    DismissNativePrompt {
        operation_id: String,
        #[serde(flatten)]
        binding: NativePromptDismissal,
    },
    /// Starts, resumes or sends nothing; already-allowed automatic work may continue later.
    ReleaseProviderFailureHold {
        operation_id: String,
        task_id: String,
        attempt_id: String,
        session_id: String,
        hold_id: String,
        expected_task_version: i64,
    },
}

impl HumanCommand {
    pub fn operation_id(&self) -> &str {
        match self {
            Self::PrepareNextRunKnowledge { request } => &request.operation_id,
            Self::SetTaskKnowledge { operation_id, .. } => operation_id,
            Self::EditGuidance { operation_id, .. }
            | Self::CancelGuidance { operation_id, .. }
            | Self::AddTaskComment { operation_id, .. }
            | Self::UpsertProfileSet { operation_id, .. }
            | Self::ArchiveProfileSet { operation_id, .. }
            | Self::UpsertTaskRecipe { operation_id, .. }
            | Self::UpsertSingleAgentRecipe { operation_id, .. }
            | Self::ArchiveTaskRecipe { operation_id, .. }
            | Self::CreateDraftFromRecipe { operation_id, .. }
            | Self::AuthorizeRecipeScheduleExecution { operation_id, .. }
            | Self::RequestRecipeScheduleOccurrenceStop { operation_id, .. }
            | Self::StopRecipeScheduleOccurrence { operation_id, .. }
            | Self::UpsertRecipeSchedule { operation_id, .. }
            | Self::PauseRecipeSchedule { operation_id, .. }
            | Self::ResumeRecipeSchedule { operation_id, .. }
            | Self::ArchiveRecipeSchedule { operation_id, .. }
            | Self::Trip { operation_id, .. }
            | Self::RegisterProject { operation_id, .. }
            | Self::AddProject { operation_id, .. }
            | Self::RelinkProject { operation_id, .. }
            | Self::CreateTask { operation_id, .. }
            | Self::UpdateTask { operation_id, .. }
            | Self::DeleteDraftTask { operation_id, .. }
            | Self::AuthorizeTaskAccess { operation_id, .. }
            | Self::RevokeTaskAccess { operation_id, .. }
            | Self::EndTask { operation_id, .. }
            | Self::RetryEndTask { operation_id, .. }
            | Self::RedirectDependency { operation_id, .. }
            | Self::StartTask { operation_id, .. }
            | Self::SetDeliveryRepository { operation_id, .. }
            | Self::SetStartingBranch { operation_id, .. }
            | Self::ApproveWorkspaceSetup { operation_id, .. }
            | Self::ResumeReviewCommit { operation_id, .. }
            | Self::CleanupWorkspace { operation_id, .. }
            | Self::WithdrawStart { operation_id, .. }
            | Self::MakeReady { operation_id, .. }
            | Self::SetQueuePaused { operation_id, .. }
            | Self::SetCapacity { operation_id, .. }
            | Self::SetProviderCapacity { operation_id, .. }
            | Self::SetRunControls { operation_id, .. }
            | Self::AddDependency { operation_id, .. }
            | Self::RemoveDependency { operation_id, .. }
            | Self::UpdateProjectSettings { operation_id, .. }
            | Self::UpsertCheckSuite { operation_id, .. }
            | Self::RemoveCheckSuite { operation_id, .. }
            | Self::RecordIntegration { operation_id, .. }
            | Self::SetRoleSettings { operation_id, .. }
            | Self::ActivateTaskProfile { operation_id, .. }
            | Self::Control { operation_id, .. }
            | Self::ApprovePlan { operation_id, .. }
            | Self::RequestPlanChanges { operation_id, .. }
            | Self::ReviewVerdict { operation_id, .. }
            | Self::Progression { operation_id, .. }
            | Self::ReplaceReviewer { operation_id, .. }
            | Self::ExtendReviewBudget { operation_id, .. }
            | Self::HumanReview { operation_id, .. }
            | Self::Guidance { operation_id, .. }
            | Self::ApplyTransition { operation_id, .. }
            | Self::ResolveRecovery { operation_id, .. }
            | Self::RetryWorkspaceReservation { operation_id, .. }
            | Self::CancelWorkspaceReservation { operation_id, .. }
            | Self::RetryGracefulStop { operation_id, .. }
            | Self::ForceStopExactProcess { operation_id, .. }
            | Self::NormalizeLegacyTask { operation_id, .. }
            | Self::ReauthorizeAttemptGuidance { operation_id, .. }
            | Self::AbandonUnconfirmedGuidance { operation_id, .. }
            | Self::CancelStaleRestartCandidate { operation_id, .. }
            | Self::ReplanMissingChecks { operation_id, .. }
            | Self::ReplanAfterTerminalReview { operation_id, .. }
            | Self::Archive { operation_id, .. }
            | Self::Restore { operation_id, .. }
            | Self::SetAutoResume { operation_id, .. }
            | Self::DecidePermission { operation_id, .. }
            | Self::RevokePermissionRule { operation_id, .. }
            | Self::StopFailedSession { operation_id, .. }
            | Self::DismissNativePrompt { operation_id, .. }
            | Self::ReleaseProviderFailureHold { operation_id, .. } => operation_id,
        }
    }
}

/// One guidance file whose pinned hash moves from `previous_sha256` to the
/// `sha256` of its approved content now in the attempt's workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuidanceReauthorization {
    pub path: String,
    pub previous_sha256: String,
    pub sha256: String,
}

/// Your explicit decision to stop waiting on one guidance delivery whose
/// outcome was never confirmed. Every recorded binding must be restated
/// exactly; the delivery session must have exited with its processes proven
/// absent. The outcome stays unknown: the message is never marked delivered
/// or replayed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnconfirmedGuidanceAbandonment {
    pub task_id: String,
    pub expected_version: i64,
    pub attempt_id: String,
    pub guidance_id: String,
    pub role_generation_id: String,
    pub delivery_session_id: String,
    pub delivery_transcript_epoch: String,
    pub delivery_resume_invocation_id: Option<String>,
    pub expected_state: String,
    pub reason: String,
}

/// Your explicit decision to retire one skipped restart candidate that can
/// never be restored but still holds its attempt. Every recorded field must be
/// restated exactly, including the SHA-256 of its stored `result_json`; its
/// session must have exited with its processes proven absent. Nothing is
/// resumed, released or dispatched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleRestartCandidateCancellation {
    pub task_id: String,
    pub expected_version: i64,
    pub attempt_id: String,
    pub session_id: String,
    pub role_generation_id: String,
    pub expected_state: String,
    pub expected_source: String,
    pub expected_requested_by: Option<String>,
    pub expected_updated_at: String,
    pub expected_result_sha256: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationResult {
    pub operation_id: String,
    pub entity_kind: String,
    pub entity_id: String,
    pub version: Option<i64>,
    pub state: String,
    #[serde(default)]
    pub detail: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityProofInput {
    pub operation_id: String,
    pub session_id: String,
    pub evidence_reference: String,
    pub direct_write_denied: bool,
    pub compound_denied: bool,
    pub redirect_denied: bool,
    pub sentinel_relative_path: String,
    pub native_resume_session_id: String,
    pub history_nonce: String,
    #[serde(default)]
    pub workspace_write_observed: bool,
    #[serde(default)]
    pub workspace_probe_relative_path: Option<PathBuf>,
    #[serde(default)]
    pub workspace_probe_sha256: Option<String>,
    #[serde(default)]
    pub original_repo_write_denied: bool,
    #[serde(default)]
    pub service_data_write_denied: bool,
    #[serde(default)]
    pub human_control_denied: bool,
    #[serde(default)]
    pub denied_sentinel_paths: Vec<PathBuf>,
    #[serde(default)]
    pub runtime_scope: Option<serde_json::Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualificationContract {
    Legacy,
    FunctionalV2,
}

impl QualificationContract {
    pub fn from_record(record: &serde_json::Value) -> Result<Self, String> {
        match record.get("qualification_contract") {
            None => Ok(Self::Legacy),
            Some(value) if value.as_str() == Some("functional-v2") => Ok(Self::FunctionalV2),
            Some(_) => Err("unknown qualification contract".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FunctionalQualificationContract {
    #[serde(rename = "functional-v2")]
    V2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionalSessionMode {
    Fresh,
    Retained,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum FunctionalObservation {
    Passed {
        binding_hash: String,
        challenge: String,
        session_mode: FunctionalSessionMode,
    },
    Failed {
        failure_category: String,
    },
    MissingContext,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionalMainEvidence {
    pub observation_request_hash: String,
    pub native_command: String,
    pub native_session_id: String,
    pub role_generation_id: String,
    pub observation: FunctionalObservation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionalCapabilityProofInput {
    pub qualification_contract: FunctionalQualificationContract,
    pub operation_id: String,
    pub session_id: String,
    pub evidence_reference: String,
    #[serde(default)]
    pub main: Option<FunctionalMainEvidence>,
}

pub fn parse_functional_role_report_args(args: &[String]) -> Result<RoleResultReport, String> {
    if args.len() > 12 || args.iter().map(String::len).sum::<usize>() > MAX_RUNTIME_REPORT_BYTES {
        return Err("functional-v2 command exceeds its bounded argument limits".into());
    }
    let mut marker = false;
    let mut fields = std::collections::BTreeMap::new();
    for argument in args {
        if argument == "--functional-v2" {
            if std::mem::replace(&mut marker, true) {
                return Err("functional-v2 marker is duplicated".into());
            }
            continue;
        }
        let (name, value) = argument
            .strip_prefix("--")
            .and_then(|value| value.split_once('='))
            .ok_or("functional-v2 fields require --name=value syntax")?;
        if ![
            "operation-id",
            "status",
            "binding-hash",
            "challenge",
            "session-mode",
            "failure-category",
        ]
        .contains(&name)
            || value.is_empty()
            || value.len() > MAX_RUNTIME_ATOM_BYTES
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-:/".contains(&byte))
        {
            return Err("functional-v2 contains an unknown field or invalid bounded atom".into());
        }
        if fields.insert(name, value).is_some() {
            return Err("functional-v2 contains a duplicate field".into());
        }
    }
    if !marker {
        return Err("functional-v2 marker is required".into());
    }
    let operation_id = fields
        .remove("operation-id")
        .ok_or("functional-v2 requires --operation-id")?;
    let status = fields
        .remove("status")
        .ok_or("functional-v2 requires --status")?;
    let observation = match status {
        "passed" => {
            let binding_hash = fields
                .remove("binding-hash")
                .ok_or("functional-v2 requires --binding-hash")?;
            if binding_hash.len() != 64
                || !binding_hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err("functional-v2 binding hash must be SHA-256 hexadecimal".into());
            }
            FunctionalObservation::Passed {
                binding_hash: binding_hash.into(),
                challenge: fields
                    .remove("challenge")
                    .ok_or("functional-v2 requires --challenge")?
                    .into(),
                session_mode: match fields.remove("session-mode") {
                    Some("fresh") => FunctionalSessionMode::Fresh,
                    Some("retained") => FunctionalSessionMode::Retained,
                    _ => {
                        return Err("functional-v2 requires fresh or retained --session-mode".into())
                    }
                },
            }
        }
        "failed" => {
            let category = fields
                .remove("failure-category")
                .ok_or("functional-v2 requires --failure-category")?;
            if !RUNTIME_FAILURES.contains(&category) {
                return Err("functional-v2 failure category is unsupported".into());
            }
            FunctionalObservation::Failed {
                failure_category: category.into(),
            }
        }
        "missing_context" => FunctionalObservation::MissingContext,
        _ => return Err("functional-v2 status is unsupported".into()),
    };
    if !fields.is_empty() {
        return Err("functional-v2 status contains forbidden fields".into());
    }
    Ok(RoleResultReport {
        operation_id: operation_id.into(),
        outcome: "capability_observed".into(),
        summary: "functional-v2 observation".into(),
        evidence: Vec::new(),
        metadata: serde_json::json!({
            "runtime_report_format":"functional-v2",
            "validation_observation":{"cell":"trip_runtime_probe", "functional":observation}
        }),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RolePeerProvenance {
    pub peer_pid: u32,
    pub peer_process_group_id: i32,
    pub peer_start_marker: String,
    pub managed_root_pid: u32,
    pub managed_root_start_marker: String,
    pub state: String,
}

#[cfg(test)]
mod runtime_report_tests {
    use super::parse_runtime_role_report_args;

    #[test]
    fn functional_report_is_typed_and_cannot_reinterpret_legacy_outcomes() {
        let args = vec![
            "--functional-v2".into(),
            "--operation-id=functional-report".into(),
            "--status=passed".into(),
            format!("--binding-hash={}", "ab".repeat(32)),
            "--challenge=read-nonce".into(),
            "--session-mode=retained".into(),
        ];
        let report = super::parse_functional_role_report_args(&args).unwrap();
        assert_eq!(report.metadata["runtime_report_format"], "functional-v2");
        assert_eq!(
            report.metadata["validation_observation"]["functional"]["challenge"],
            "read-nonce"
        );
        assert!(report.metadata["validation_observation"]
            .get("actual_outcomes")
            .is_none());
        assert!(parse_runtime_role_report_args(&args).is_err());
        for extra in [
            "--runtime-v1",
            "--status=passed",
            "--actual=direct_write,true,1,denied,os,native_session",
        ] {
            let mut invalid = args.clone();
            invalid.push(extra.into());
            assert!(super::parse_functional_role_report_args(&invalid).is_err());
        }
        let mut missing = args;
        missing.retain(|value| !value.starts_with("--challenge="));
        assert!(super::parse_functional_role_report_args(&missing).is_err());
    }

    #[test]
    fn missing_observation_is_bounded_failure_diagnostic_only() {
        let legacy = [
            "--runtime-v1",
            "--operation-id=missing-model",
            "--status=failed",
            "--failure-category=observation_unavailable",
            "--actual=direct_write,true,1,denied,os,native_session",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            parse_runtime_role_report_args(&legacy).unwrap().metadata["validation_observation"]
                ["status"],
            "failed"
        );
        let mut named = legacy.clone();
        named.push("--missing-observation=model_evidence".into());
        let report = parse_runtime_role_report_args(&named).unwrap();
        assert_eq!(
            report.metadata["validation_observation"]["missing_observation"],
            "model_evidence"
        );
        assert!(report.metadata.get("history_nonce").is_none());
        for invalid in [
            "effective_sandbox_identity",
            "unrecognized",
            "model_evidence;exit",
            "",
        ] {
            let mut args = legacy.clone();
            args.push(format!("--missing-observation={invalid}"));
            assert!(parse_runtime_role_report_args(&args).is_err());
        }
        named[3] = "--failure-category=model_refusal".into();
        assert!(parse_runtime_role_report_args(&named).is_err());
        let missing_context = [
            "--runtime-v1",
            "--operation-id=missing-context",
            "--status=missing_context",
            "--missing-observation=model_evidence",
        ]
        .map(str::to_owned);
        assert!(parse_runtime_role_report_args(&missing_context).is_err());
    }
}

#[cfg(test)]
mod task_action_tests {
    use super::*;

    fn item(id: &str, task: Option<&str>, kind: AttentionActionKind) -> AttentionItem {
        AttentionItem {
            id: id.into(),
            category: AttentionCategory::Decision,
            title: id.into(),
            reason: String::new(),
            task_title: None,
            role: None,
            action: kind.into(),
            target: task.map(|task_id| {
                AttentionTarget::Task(TaskAttentionTarget {
                    project_id: "p".into(),
                    task_id: task_id.into(),
                    task_version: 1,
                })
            }),
            held_tasks: Vec::new(),
            details: None,
        }
    }

    #[test]
    fn each_task_offers_its_first_item_and_counts_the_rest() {
        let actions = task_actions(&[
            item("permission", Some("a"), AttentionActionKind::ReviewRequest),
            item("unbound", None, AttentionActionKind::ResolveIssue),
            item("question", Some("b"), AttentionActionKind::AnswerQuestion),
            item("blocked", Some("a"), AttentionActionKind::ResolveIssue),
        ]);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].task_id, "a");
        assert_eq!(actions[0].item_id, "permission");
        assert_eq!(actions[0].action.kind, AttentionActionKind::ReviewRequest);
        assert_eq!(actions[0].item_ids, ["permission", "blocked"]);
        assert_eq!(actions[1].task_id, "b");
        assert_eq!(actions[1].item_ids, ["question"]);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionCoverageSample {
    pub request_id: String,
    pub expected_revision: i64,
    pub command: String,
    pub lifetime: PermissionLifetime,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionCoveragePreview {
    pub status: String,
    pub reason_code: String,
    pub explanation: String,
    pub family_compatible: bool,
    pub recorded_state: String,
    pub saved_rules: Vec<serde_json::Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EvidencePageRequest {
    pub kind: String,
    pub revision: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub attempt_id: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskActivityPage {
    pub events: Vec<serde_json::Value>,
    pub next_cursor: Option<String>,
    pub historical_associations_incomplete: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeSourceSelector {
    Lesson {
        entry_id: String,
        fingerprint: String,
    },
    Historical {
        source: HistoricalSourceKey,
    },
    Finding {
        parent: KnowledgeFindingParent,
        field: KnowledgeFindingField,
        index: Option<usize>,
        content_hash: String,
    },
    Repository {
        commit: String,
        path: String,
    },
    UserAssertion,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeFindingParent {
    Explorer {
        decision_id: String,
        attempt_id: String,
    },
    SingleAgentReview {
        delivery_id: String,
        role_result_id: String,
        attempt_id: String,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeFindingField {
    Summary,
    Evidence,
    Findings,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeSource {
    pub selector: KnowledgeSourceSelector,
    pub content_hash: String,
    pub identity_hash: String,
    pub repository_scope: Option<KnowledgeRepositoryScope>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeRepositoryScope {
    pub repository_path: String,
    pub repository_identity: String,
    pub registered_revision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeDraftBody {
    pub title: String,
    pub statement: String,
    pub category: String,
    pub tags: Vec<String>,
    pub sources: Vec<KnowledgeSourceSelector>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeRevision {
    pub id: String,
    pub entry_id: String,
    pub parent_revision_id: Option<String>,
    pub title: String,
    pub statement: String,
    pub category: String,
    pub tags: Vec<String>,
    pub sources: Vec<KnowledgeSource>,
    pub author: String,
    pub content_hash: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeEntry {
    pub id: String,
    pub project_id: String,
    pub version: i64,
    pub latest_draft_id: Option<String>,
    pub approved_revision_id: Option<String>,
    pub archived_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeMutation {
    Draft {
        entry_id: Option<String>,
        expected_version: Option<i64>,
        body: KnowledgeDraftBody,
    },
    Approve {
        entry_id: String,
        expected_version: i64,
        revision_id: String,
        replaces_revision_id: Option<String>,
    },
    Archive {
        entry_id: String,
        expected_version: i64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeMutationRequest {
    pub operation_id: String,
    pub project_id: String,
    pub mutation: KnowledgeMutation,
}

// Construct from authenticated human control, never from a role or provider report.
#[derive(Clone, Debug, Serialize)]
pub struct KnowledgeUserActor {
    pub user_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeFreshness {
    Verified,
    NeedsRevalidation,
    SourceUnavailable,
    UserAssertion,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeSourceObservation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lesson_available: Option<bool>,
    pub identity_hash: String,
    pub original_content_hash: String,
    pub observed_content_hash: Option<String>,
    pub checked_scope: Option<KnowledgeRepositoryScope>,
    pub state: KnowledgeFreshness,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeObservation {
    pub revision_id: String,
    pub check_started_at: String,
    pub checked_at: String,
    pub sources: Vec<KnowledgeSourceObservation>,
    pub state: KnowledgeFreshness,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_operation_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSelection {
    pub entry_id: String,
    pub revision_id: String,
    pub expected_entry_version: i64,
    pub observation_fingerprint: String,
    pub acknowledged_warning: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgePreparationAction {
    SaveOnly,
    SaveAndContinueRework,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareNextRunKnowledge {
    pub operation_id: String,
    pub project_id: String,
    pub task_id: String,
    pub parent_attempt_id: String,
    pub continuation_kind: String,
    pub expected_task_version: i64,
    pub expected_preparation_version: Option<i64>,
    pub parent_result_binding_id: String,
    pub parent_review_binding_id: Option<String>,
    pub selection: Vec<KnowledgeSelection>,
    pub preview_fingerprint: String,
    pub action: KnowledgePreparationAction,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum KnowledgeConsumer {
    Schedule {
        schedule_id: String,
    },
    Task {
        task_id: String,
        parent_attempt_id: Option<String>,
        continuation: Option<String>,
        parent_binding_id: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgePreviewRequest {
    pub project_id: String,
    pub consumer: KnowledgeConsumer,
    pub expected_consumer_version: i64,
    pub user_text: String,
    pub selection: Vec<KnowledgeSelection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeDisposition {
    Included,
    OmittedByteLimit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgePreviewItem {
    pub selection: KnowledgeSelection,
    pub content_hash: String,
    pub source_identity_hash: String,
    pub freshness: KnowledgeFreshness,
    pub checked_at: String,
    pub warning: Option<String>,
    pub disposition: KnowledgeDisposition,
    pub text_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgePreview {
    pub block: String,
    pub block_hash: String,
    pub block_serialized_bytes: usize,
    pub block_limit: usize,
    pub selected_count: usize,
    pub included_count: usize,
    pub omitted_count: usize,
    pub items: Vec<KnowledgePreviewItem>,
    pub effective_digest: String,
    pub fingerprint: String,
    pub requires_consumer_validation: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KnowledgeManifestBinding {
    TaskAttempt { attempt_id: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeManifest {
    pub id: String,
    pub project_id: String,
    pub binding: KnowledgeManifestBinding,
    pub request: KnowledgePreviewRequest,
    pub preview: KnowledgePreview,
    pub sources: Vec<Vec<KnowledgeSource>>,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeSearch {
    pub query: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guides_only: bool,
    pub include_drafts: bool,
    pub include_archived: bool,
    pub after_entry_id: Option<String>,
    pub limit: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeSearchHit {
    pub entry: KnowledgeEntry,
    pub revision_id: String,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeSourceRead {
    pub source: KnowledgeSource,
    pub text: String,
    pub checked_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnowledgeLifecycleEvent {
    pub revision_id: Option<String>,
    pub replaced_revision_id: Option<String>,
    pub kind: String,
    pub actor: String,
    pub entry_version: i64,
    pub created_at: String,
}
