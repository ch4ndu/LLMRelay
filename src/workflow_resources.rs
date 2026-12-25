use crate::domain::RoleKind;
use anyhow::{ensure, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub const WORKFLOW_VERSION: &str = crate::trip::WORKFLOW_ID;
pub const WORKFLOW: &str =
    include_str!("../resources/workflows/trip-explorer-0.19.0-agentpane-1.json");
pub const OVERLAY: &str = include_str!("../resources/prompts/trip-overlay.md");
const PROGRESSION_POLICY: &str = include_str!(
    "../resources/trip-explorer/0.19.0/skills/trip-explorer-workflow/assets/progression-policy.json"
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgressionPolicy {
    schema: u32,
    version: String,
    review_budgets: ReviewBudgets,
    user_overridable: Vec<String>,
    preserve_verdicts: bool,
    scope: String,
    role_selection: RoleSelection,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleSelection {
    scope: String,
    source: String,
    preserve_defaults: bool,
    require_qualified_profile: bool,
}

fn parse_policy(input: &str) -> Result<ProgressionPolicy> {
    let policy: ProgressionPolicy = serde_json::from_str(input)?;
    // Validate the upstream declaration without granting chat authority over task assignments.
    let selection = &policy.role_selection;
    ensure!(
        selection.scope == "manager_conversation"
            && selection.source == "explicit_user_choice"
            && selection.preserve_defaults
            && selection.require_qualified_profile,
        "Unsupported embedded role selection policy"
    );
    Ok(policy)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewBudgets {
    plan: ReviewAllowance,
    code: ReviewAllowance,
    #[serde(rename = "final")]
    final_review: FinalAllowance,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewAllowance {
    initial: i64,
    user_extendable: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalAllowance {
    initial: i64,
    automatic_repair_cycles: i64,
    separate_recheck: bool,
    user_extendable: bool,
}

fn progression_policy() -> Result<&'static ReviewBudgets> {
    static POLICY: OnceLock<Result<ReviewBudgets>> = OnceLock::new();
    POLICY
        .get_or_init(|| {
            let policy = parse_policy(PROGRESSION_POLICY)?;
            let budgets = policy.review_budgets;
            ensure!(
                policy.schema == 1
                    && policy.version == crate::trip::PACKAGE_VERSION
                    && policy.scope == "task"
                    && policy.preserve_verdicts
                    && policy.user_overridable
                        == [
                            "exploration",
                            "planning",
                            "plan_review",
                            "code_review",
                            "checks",
                            "final_review",
                            "final_repair",
                            "manager_handoff",
                            "acceptance",
                        ]
                    && budgets.plan.initial == 5
                    && budgets.plan.user_extendable
                    && budgets.code.initial == 5
                    && budgets.code.user_extendable
                    && budgets.final_review.initial == 1
                    && budgets.final_review.automatic_repair_cycles == 1
                    && budgets.final_review.separate_recheck
                    && budgets.final_review.user_extendable,
                "Unsupported embedded task review policy"
            );
            Ok(budgets)
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("Invalid bundled TRIP policy: {error}"))
}

pub(crate) fn require_progression_policy() -> Result<()> {
    progression_policy().map(|_| ())
}

pub fn progression_allowances() -> [(&'static str, i64); 3] {
    // Read-only projections remain available if admission rejects a damaged bundle.
    let Ok(budgets) = progression_policy() else {
        return [("plan", 0), ("code", 0), ("final", 0)];
    };
    [
        ("plan", budgets.plan.initial),
        ("code", budgets.code.initial),
        ("final", budgets.final_review.initial),
    ]
}

#[test]
fn progression_policy_matches_workflow_and_seed_allowances() -> Result<()> {
    require_progression_policy()?;
    let workflow: serde_json::Value = serde_json::from_str(WORKFLOW)?;
    let policy: serde_json::Value = serde_json::from_str(PROGRESSION_POLICY)?;
    assert_eq!(workflow["id"], WORKFLOW_VERSION);
    assert_eq!(workflow["package_version"], policy["version"]);
    for key in [
        "review_budgets",
        "user_overridable",
        "preserve_verdicts",
        "scope",
        "role_selection",
    ] {
        assert_eq!(workflow[key], policy[key], "{key}");
    }
    for (kind, allowance) in progression_allowances() {
        assert_eq!(workflow["review_budgets"][kind]["initial"], allowance);
    }
    Ok(())
}

#[test]
fn role_selection_requires_explicit_qualified_choices_and_preserved_defaults() -> Result<()> {
    use serde_json::{json, Value};

    let original: Value = serde_json::from_str(PROGRESSION_POLICY)?;
    for (key, value) in [
        ("scope", json!("project")),
        ("source", json!("automatic")),
        ("preserve_defaults", json!(false)),
        ("require_qualified_profile", json!(false)),
        ("allow_fallback", json!(true)),
    ] {
        let mut changed = original.clone();
        changed["role_selection"][key] = value;
        assert!(parse_policy(&changed.to_string()).is_err(), "{key}");
    }
    let mut missing = original;
    missing.as_object_mut().unwrap().remove("role_selection");
    assert!(parse_policy(&missing.to_string()).is_err());
    Ok(())
}

pub fn workflow_hash() -> String {
    let identity = serde_json::json!({
        "workflow": WORKFLOW,
        "overlay": OVERLAY,
        "upstream_source_hash": crate::trip::source_hash(),
    });
    hex::encode(Sha256::digest(
        serde_json::to_vec(&identity).expect("serialize embedded workflow identity"),
    ))
}

pub fn role_prompt(role: RoleKind) -> &'static str {
    match role {
        RoleKind::Manager => include_str!("../resources/prompts/manager.md"),
        RoleKind::Explorer => include_str!("../resources/prompts/explorer.md"),
        RoleKind::PlanReviewer => include_str!("../resources/prompts/plan-reviewer.md"),
        RoleKind::Implementer => include_str!("../resources/prompts/implementer.md"),
        RoleKind::CodeReviewer => include_str!("../resources/prompts/code-reviewer.md"),
        RoleKind::FinalReviewer => include_str!("../resources/prompts/final-reviewer.md"),
    }
}

pub fn prompt_hash(role: RoleKind) -> String {
    hex::encode(Sha256::digest(
        [role_prompt(role).as_bytes(), OVERLAY.as_bytes()].concat(),
    ))
}

/// The bundled Single agent definition. Its content hash is independent of
/// the TRIP workflow identity above and never substitutes for it.
pub const SINGLE_AGENT_DEFINITION: &str =
    include_str!("../resources/workflows/single-agent-v1.json");
pub const SINGLE_AGENT_PROMPT: &str = include_str!("../resources/prompts/single-agent.md");
pub const SINGLE_AGENT_DEFINITION_ID: &str = "agentpane-single-agent-v1";
pub const SINGLE_AGENT_DEFINITION_VERSION: &str = "1";
pub const SINGLE_AGENT_EVALUATOR_ID: &str = "agentpane-single-agent-evaluator";
pub const SINGLE_AGENT_EVALUATOR_REVISION: i64 = 1;
pub const SINGLE_AGENT_RESULT_SCHEMA_REVISION: i64 = 1;

pub fn single_agent_definition_hash() -> String {
    hex::encode(Sha256::digest(SINGLE_AGENT_DEFINITION.as_bytes()))
}

pub fn single_agent_prompt_hash() -> String {
    hex::encode(Sha256::digest(SINGLE_AGENT_PROMPT.as_bytes()))
}

pub struct SingleAgentDefinition {
    pub id: &'static str,
    pub version: &'static str,
    pub text: &'static str,
    pub prompt: &'static str,
}

impl SingleAgentDefinition {
    pub fn hash(&self) -> String {
        hex::encode(Sha256::digest(self.text.as_bytes()))
    }
    pub fn prompt_hash(&self) -> String {
        hex::encode(Sha256::digest(self.prompt.as_bytes()))
    }
}

pub fn single_agent_definition(
    preset: crate::domain::SingleAgentPreset,
) -> Result<SingleAgentDefinition> {
    preset.require_supported()?;
    Ok(SingleAgentDefinition {
        id: SINGLE_AGENT_DEFINITION_ID,
        version: SINGLE_AGENT_DEFINITION_VERSION,
        text: SINGLE_AGENT_DEFINITION,
        prompt: SINGLE_AGENT_PROMPT,
    })
}

pub fn preset_for_definition(id: &str) -> Result<crate::domain::SingleAgentPreset> {
    use crate::domain::SingleAgentPreset;
    match id {
        SINGLE_AGENT_DEFINITION_ID => Ok(SingleAgentPreset::SingleAgent),
        "agentpane-repository-research-v1" => Ok(SingleAgentPreset::RepositoryResearch),
        "agentpane-build-and-review-v1" => Ok(SingleAgentPreset::BuildAndReview),
        _ => anyhow::bail!("This workflow definition is unavailable in the installed release"),
    }
}

pub fn render(role: RoleKind, context: &serde_json::Value) -> Result<String> {
    Ok(format!(
        "{}\n\n{}\n\nWorkflow version: {}\nWorkflow hash: {}\nUpstream source hash: {}\nOverlay hash: {}\nTask-scoped invocation context:\n{}",
        role_prompt(role).trim(),
        OVERLAY.trim(),
        WORKFLOW_VERSION,
        workflow_hash(),
        crate::trip::source_hash(),
        crate::trip::overlay_hash(),
        serde_json::to_string_pretty(context)?
    ))
}
