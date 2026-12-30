use super::{Provider, RoleKind};
use serde::{Deserialize, Serialize};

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
