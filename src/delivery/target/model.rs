use crate::delivery::{oid, valid_repository};
use crate::store::json_hash;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Compare,
    Verify,
    Stop,
    Approve,
    Hold,
    ReleaseHold,
    Grant,
    SetLimit,
    Link,
    CancelLink,
    InspectIntegration,
    RecordIntegration,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    Approved,
    RequestChanges,
    NeedsRework,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    pub request_id: String,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HoldReason {
    NeedsInput,
    NeedsReviewBudget,
    NeedsHumanReview,
    ReviewNeedsRework,
    #[serde(rename = "workflow.review_budget_exhausted")]
    ReviewBudgetExhausted,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub task_id: String,
    pub attempt_id: String,
    pub task_version: i64,
    pub workspace_id: String,
    pub workspace_generation: String,
    pub branch: String,
    pub branch_generation: String,
    pub base: String,
    pub head: String,
    pub round_id: String,
    pub snapshot_id: String,
    pub candidate_hash: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub accepted_snapshot_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub review: Option<Review>,
    pub cleared: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub prior_hold: Option<HoldReason>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Observation {
    Unknown,
    Absent,
    Commit(String),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Remote {
    pub repository: String,
    pub target: Observation,
    pub head: Observation,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub registration: String,
    pub branch: String,
    pub local: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub remote: Option<Remote>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Method {
    Squash,
    Merge,
    Rebase,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectedCheck {
    pub id: String,
    pub input_hash: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoint {
    pub source: Source,
    pub target: Target,
    pub method: Method,
    pub git_hash: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub selected_input_hash: Option<String>,
    pub configuration_hash: String,
    pub checks: Vec<SelectedCheck>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub combined_tree: Option<String>,
}

pub(super) fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn identifier(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 128
        && !value.contains(['/', '\\'])
        && !value.chars().any(char::is_control)
}

impl Source {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.task_version > 0
                && [
                    &self.task_id,
                    &self.attempt_id,
                    &self.workspace_id,
                    &self.branch_generation,
                    &self.round_id,
                    &self.snapshot_id,
                ]
                .iter()
                .all(|id| identifier(id))
                && self.accepted_snapshot_id.as_deref().is_none_or(identifier)
                && self
                    .review
                    .as_ref()
                    .is_none_or(|r| identifier(&r.request_id))
                && (!self.cleared
                    || (self.accepted_snapshot_id.is_none()
                        && self.prior_hold.is_some()
                        && self
                            .review
                            .as_ref()
                            .is_some_and(|r| r.verdict != Verdict::Approved)))
                && self.branch == crate::workspace::branch::task_name(&self.task_id)
                && oid(&self.base)
                && oid(&self.head)
                && hash(&self.workspace_generation)
                && hash(&self.candidate_hash),
            "Review the saved task branch and candidate again."
        );
        Ok(())
    }
}

impl Checkpoint {
    // A comparison operation identifies a visit to these inputs. It is deliberately
    // separate from the content digest, including when a target moves back.
    pub(crate) fn identity(&self) -> Result<String> {
        self.source.validate()?;
        let target = &self.target;
        ensure!(
            hash(&target.registration)
                && crate::workspace::branch::valid(&target.branch)
                && oid(&target.local)
                && target.remote.as_ref().is_none_or(|remote| {
                    valid_repository(&remote.repository)
                        && [&remote.target, &remote.head].iter().all(|r| match r {
                            Observation::Commit(id) => oid(id),
                            Observation::Absent | Observation::Unknown => true,
                        })
                }),
            "Check the registered repository and target branches."
        );
        let mut selected = std::collections::HashSet::new();
        ensure!(
            hash(&self.git_hash)
                && hash(&self.configuration_hash)
                && self.selected_input_hash.as_deref().is_none_or(hash)
                && self.combined_tree.as_deref().is_none_or(oid)
                && self.checks.len() <= 64
                && self.checks.iter().all(|check| {
                    identifier(&check.id) && hash(&check.input_hash) && selected.insert(&check.id)
                }),
            "Refresh the combined tree and selected checks."
        );
        json_hash(&("target-checkpoint-v1", self))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub path: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous_path: Option<String>,
    pub old_mode: String,
    pub new_mode: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub before: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub after: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Revision {
    pub parent: String,
    pub commit: String,
    pub tree: String,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Combination {
    Clean { tree: String, changes: Vec<Change> },
    Conflict { paths: Vec<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Comparison {
    pub target_changes: Vec<Change>,
    pub task_changes: Vec<Change>,
    pub affected_inputs: Vec<String>,
    pub original: Vec<Revision>,
    pub combined: Combination,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replay {
    pub original: Revision,
    #[serde(deserialize_with = "Option::deserialize")]
    pub replacement: Option<Revision>,
    pub conflicts: Vec<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckOutcome {
    Passed,
    Failed,
    Stopped,
    Interrupted,
    Unsupported,
    NoChecks,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Verification {
    pub operation_id: String,
    pub proposal_id: String,
    pub checkpoint_hash: String,
    pub outcome: CheckOutcome,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rounds<T> {
    pub plan: T,
    pub code: T,
    pub final_review: T,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Allowance {
    pub initial_left: i64,
    pub extension_left: i64,
    pub spent: i64,
    pub reserved: i64,
    pub needed: i64,
    pub missing: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Quote {
    pub proposal_id: String,
    pub version: i64,
    pub rounds: Rounds<Allowance>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub delivery_cap: Option<i64>,
    pub spent: i64,
    pub reserved: i64,
    pub missing_total: i64,
    pub used_repairs: i64,
    pub extra_repairs: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Grant {
    Add(Rounds<i64>),
    SetLimit(i64),
}
