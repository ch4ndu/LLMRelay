use super::model::{
    hash, Action, CheckOutcome, Checkpoint, Comparison, Quote, Replay, Rounds, SelectedCheck,
    Target,
};
use super::{verify::Plan, OperationState};
use crate::checks::CheckSpec;
use crate::delivery::oid;
use crate::store::json_hash;
use crate::workspace::overlay::Input;
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

pub(crate) const QUERY: &str = "/api/delivery/target";
pub(crate) const COMMAND: &str = "/api/delivery/command";

fn operation(id: &str) -> bool {
    crate::delivery::operation(id) && !id.bytes().any(|b| b.is_ascii_uppercase())
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    TargetReview,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    pub project_id: String,
    pub task_id: String,
    pub attempt_id: Option<String>,
    pub task_version: i64,
}

impl Scope {
    fn valid(&self) -> bool {
        self.task_version > 0
            && [&self.project_id, &self.task_id]
                .into_iter()
                .chain(self.attempt_id.iter())
                .all(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && !id.contains(['/', '\\'])
                        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
                })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    kind: Kind,
    pub target: Scope,
    pub lookup_id: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Command {
    kind: Kind,
    pub target: Scope,
    pub operation_id: String,
    pub authorization: String,
    pub proposal_id: Option<String>,
    pub decision: Decision,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReplayKind {
    Unpublished,
    Replacement,
    Repair,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Decision {
    Compare {
        live: bool,
    },
    Verify {},
    Stop {
        stops_operation_id: String,
    },
    Approve {
        verification_id: String,
        manual: bool,
    },
    Hold {},
    ReleaseHold {},
    Grant {
        quote_version: i64,
        rounds: Rounds<i64>,
    },
    SetLimit {
        quote_version: i64,
        delivery_cap: i64,
    },
    Link {
        changed_scope: bool,
        replay: ReplayKind,
        revisions: Vec<String>,
        quote_version: Option<i64>,
    },
    CancelLink {
        link_id: String,
    },
    InspectIntegration {},
    RecordIntegration {
        inspection_id: String,
    },
}

impl Decision {
    pub(crate) fn action(&self) -> Action {
        match self {
            Self::Compare { .. } => Action::Compare,
            Self::Verify {} => Action::Verify,
            Self::Stop { .. } => Action::Stop,
            Self::Approve { .. } => Action::Approve,
            Self::Hold {} => Action::Hold,
            Self::ReleaseHold {} => Action::ReleaseHold,
            Self::Grant { .. } => Action::Grant,
            Self::SetLimit { .. } => Action::SetLimit,
            Self::Link { .. } => Action::Link,
            Self::CancelLink { .. } => Action::CancelLink,
            Self::InspectIntegration {} => Action::InspectIntegration,
            Self::RecordIntegration { .. } => Action::RecordIntegration,
        }
    }

    fn valid(&self, id: &str) -> bool {
        let prior = |other: &str| operation(other) && other != id;
        match self {
            Self::Compare { .. }
            | Self::Verify {}
            | Self::Hold {}
            | Self::ReleaseHold {}
            | Self::InspectIntegration {} => true,
            Self::Stop { stops_operation_id } => prior(stops_operation_id),
            Self::Approve {
                verification_id, ..
            } => prior(verification_id),
            Self::CancelLink { link_id } => prior(link_id),
            Self::RecordIntegration { inspection_id } => prior(inspection_id),
            Self::Grant {
                quote_version,
                rounds,
            } => {
                let counts = [rounds.plan, rounds.code, rounds.final_review];
                *quote_version > 0
                    && counts.iter().all(|n| *n >= 0)
                    && counts.iter().any(|n| *n > 0)
            }
            Self::SetLimit {
                quote_version,
                delivery_cap,
            } => *quote_version > 0 && *delivery_cap > 0,
            Self::Link {
                revisions,
                quote_version,
                ..
            } => {
                (1..=64).contains(&revisions.len())
                    && revisions
                        .iter()
                        .enumerate()
                        .all(|(i, commit)| oid(commit) && !revisions[..i].contains(commit))
                    && quote_version.is_none_or(|v| v > 0)
            }
        }
    }
}

// Round-trip equality also rejects omitted nullable fields and alternative JSON shapes.
fn exact<T: DeserializeOwned + Serialize>(body: &Value) -> Result<T> {
    ensure!(
        serde_json::to_vec(body)?.len() <= 16 * 1024,
        "Target request is too large."
    );
    let parsed: T = serde_json::from_value(body.clone())
        .map_err(|_| anyhow::anyhow!("Invalid target request."))?;
    ensure!(
        serde_json::to_value(&parsed)? == *body,
        "Invalid target fields."
    );
    Ok(parsed)
}

pub(crate) fn query(path: &str, body: &Value) -> Result<Query> {
    ensure!(path == QUERY, "Invalid target query path.");
    let q: Query = exact(body)?;
    ensure!(
        q.target.valid() && q.lookup_id.as_deref().is_none_or(operation),
        "Invalid target query."
    );
    Ok(q)
}

pub(crate) fn command(path: &str, body: &Value) -> Result<Command> {
    ensure!(path == COMMAND, "Invalid target command path.");
    let c: Command = exact(body)?;
    ensure!(
        c.target.valid()
            && c.target.attempt_id.is_some()
            && operation(&c.operation_id)
            && hash(&c.authorization)
            && c.decision.valid(&c.operation_id)
            && match c.proposal_id.as_deref() {
                Some(id) => operation(id) && id != c.operation_id,
                None => matches!(c.decision, Decision::Compare { .. } | Decision::Stop { .. }),
            },
        "Invalid target command."
    );
    Ok(c)
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Unavailable,
    Idle,
    Busy,
    Held,
    Pending,
    Uncertain,
    Replacement,
    Success,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    ReviewSetup,
    WaitForRound,
    PauseNow,
    ClosePane,
    ResolveRequest,
    RefreshComparison,
    CheckRemote,
    MissingHistory,
    RewrittenHistory,
    ChangedInputs,
    UnsupportedInputs,
    InputTooLarge,
    CheckOwnership,
    ReviewConflicts,
    ReviewScope,
    RunChecks,
    ChecksFailed,
    VerifyManually,
    AddRounds,
    RaiseLimit,
    ReviewReplacement,
    InspectResult,
    CheckStatus,
}

#[derive(Serialize)]
pub(crate) struct Choice {
    pub action: Action,
    pub blocked: Option<Reason>,
}

#[derive(Serialize)]
pub(crate) struct Replacement<'a> {
    pub link_id: &'a str,
    pub successor_task_id: &'a str,
    pub replay: &'a [Replay],
}

#[derive(Serialize)]
pub(crate) struct Inspection<'a> {
    pub operation_id: &'a str,
    pub commit: &'a str,
    pub first_parent: &'a str,
    pub tree: &'a str,
    pub recorded: bool,
}

#[derive(Serialize)]
pub(crate) struct Evidence<'a> {
    pub verification_id: &'a str,
    pub outcome: CheckOutcome,
    pub manual_required: bool,
}

#[derive(Serialize)]
pub(crate) struct Advisory<'a> {
    pub base: &'a str,
    pub head: &'a str,
    pub target: &'a Target,
}

pub(crate) struct Commands<'a> {
    configuration: &'a str,
    checks: &'a [SelectedCheck],
    specs: &'a [CheckSpec],
}

impl<'a> From<&'a Plan> for Commands<'a> {
    fn from(plan: &'a Plan) -> Self {
        Self {
            configuration: &plan.configuration_hash,
            checks: &plan.checks,
            specs: &plan.commands,
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Report<'a> {
    pub target: &'a Scope,
    pub stage: Stage,
    pub reason: Option<Reason>,
    pub actions: &'a [Choice],
    pub live_blocked: Option<Reason>,
    pub active_operation_id: Option<&'a str>,
    pub proposal_id: Option<&'a str>,
    #[serde(skip)]
    pub hold_id: Option<&'a str>,
    pub approval_id: Option<&'a str>,
    pub observed: Option<Advisory<'a>>,
    pub checkpoint: Option<&'a Checkpoint>,
    #[serde(serialize_with = "show_commands")]
    pub commands: Option<Commands<'a>>,
    #[serde(serialize_with = "show_input")]
    pub selected_input: Option<&'a Input>,
    pub comparison: Option<&'a Comparison>,
    pub evidence: Option<Evidence<'a>>,
    pub quote: Option<&'a Quote>,
    pub changed_scope: bool,
    pub replay_options: &'a [ReplayKind],
    pub replacement: Option<Replacement<'a>>,
    pub inspection: Option<Inspection<'a>>,
}

#[derive(Serialize)]
pub(crate) struct View<'a> {
    kind: Kind,
    authorization: String,
    report: Report<'a>,
    receipt: Option<Receipt>,
}

fn show_commands<S: serde::Serializer>(
    plan: &Option<Commands<'_>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    plan.as_ref()
        .map_or(&[][..], |p| p.specs)
        .serialize(serializer)
}

fn show_input<S: serde::Serializer>(
    input: &Option<&Input>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    input.map(Input::public).serialize(serializer)
}

impl<'a> Commands<'a> {
    // Restored commands are display data. Execution requires a fresh private plan.
    pub(super) fn restored(saved: &'a super::history::Saved) -> Option<Self> {
        Some(Self {
            configuration: &saved.point().configuration_hash,
            checks: &saved.point().checks,
            specs: saved.commands()?,
        })
    }
}

pub(super) fn validate_commands(commands: &[CheckSpec]) -> Result<()> {
    ensure!(commands.len() <= 64, "Too many selected checks.");
    for spec in commands {
        let executable = spec.executable.to_str();
        ensure!(
            executable.is_some_and(|s| s.len() <= 1024)
                && matches!(
                    spec.executable.parent().and_then(|p| p.to_str()),
                    Some("/bin" | "/usr/bin")
                )
                && spec
                    .executable
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(crate::workspace::setup::safe_label)
                && spec
                    .cwd
                    .to_str()
                    .is_some_and(|s| { s.len() <= 1024 && crate::workspace::setup::safe_label(s) })
                && (1..=3600).contains(&spec.timeout_seconds)
                && crate::permissions::validate_check_command(executable, &spec.arguments, None)
                    .is_ok()
                && spec
                    .arguments
                    .iter()
                    .all(|arg| crate::workspace::setup::safe_label(arg)),
            "Review the configured check in project setup."
        );
    }
    ensure!(
        serde_json::to_vec(commands)?.len() <= 128 * 1024,
        "The selected commands are too large to display."
    );
    Ok(())
}

impl<'a> Report<'a> {
    fn authorization(&self) -> Result<String> {
        if let Some(observed) = &self.observed {
            ensure!(
                oid(observed.base) && oid(observed.head) && oid(&observed.target.local),
                "Check the current task and target branches."
            );
        }
        if let Some(point) = self.checkpoint {
            point.identity()?;
            ensure!(
                point.source.task_id == self.target.task_id
                    && Some(point.source.attempt_id.as_str()) == self.target.attempt_id.as_deref(),
                "Refresh the selected task."
            );
        }
        if let Some(plan) = &self.commands {
            ensure!(
                self.checkpoint.is_some_and(|point| {
                    point.configuration_hash == plan.configuration
                        && point.checks.as_slice() == plan.checks
                        && point.combined_tree.is_some()
                        && point.checks.len() == plan.specs.len()
                }),
                "Refresh the selected checks."
            );
            validate_commands(plan.specs)?;
        }
        if let Some(input) = self.selected_input {
            ensure!(
                input.valid()
                    && self
                        .checkpoint
                        .is_some_and(|p| input.commit == p.source.base)
                    && self.checkpoint.and_then(|p| p.selected_input_hash.as_ref())
                        == Some(&json_hash(input)?),
                "Review the selected edits again."
            );
        }
        for choice in self.actions.iter().filter(|c| c.blocked.is_none()) {
            if matches!(choice.action, Action::Verify | Action::Approve) {
                ensure!(self.commands.is_some(), "Review the verification plan.");
            }
            if matches!(
                choice.action,
                Action::Link | Action::Verify | Action::Approve | Action::ReleaseHold
            ) {
                ensure!(
                    self.checkpoint.is_some_and(|p| {
                        p.selected_input_hash.is_none() || self.selected_input.is_some()
                    }),
                    "Review all selected edits."
                );
            }
        }
        if let Some(quote) = self.quote {
            ensure!(
                Some(quote.proposal_id.as_str()) == self.proposal_id
                    && quote.version == self.target.task_version,
                "Refresh the review allowances."
            );
        }
        // Two holds of the same proposal can otherwise present identical reports.
        let bytes = match self.hold_id {
            Some(id) => serde_json::to_vec(&("target-review-v1", self, id))?,
            None => serde_json::to_vec(&("target-review-v1", self))?,
        };
        ensure!(
            bytes.len() <= 16 * 1024 * 1024 - 32 * 1024,
            "The target report is too large to display."
        );
        Ok(crate::delivery::digest(&bytes))
    }

    fn permits(&self, decision: &Decision) -> bool {
        let action = decision.action();
        if !self
            .actions
            .iter()
            .any(|c| c.action == action && c.blocked.is_none())
        {
            return false;
        }
        match decision {
            Decision::Compare { live } => !*live || self.live_blocked.is_none(),
            Decision::Verify {} | Decision::Hold {} | Decision::InspectIntegration {} => true,
            Decision::ReleaseHold {} => self.hold_id.is_some() && self.proposal_id.is_some(),
            Decision::Stop { stops_operation_id } => {
                self.active_operation_id == Some(stops_operation_id.as_str())
            }
            Decision::Approve {
                verification_id,
                manual,
            } => self.evidence.as_ref().is_some_and(|e| {
                e.verification_id == verification_id
                    && e.manual_required == *manual
                    && self.commands.as_ref().is_some_and(|plan| {
                        if plan.specs.is_empty() {
                            e.outcome == CheckOutcome::NoChecks && *manual
                        } else {
                            e.outcome == CheckOutcome::Passed
                        }
                    })
            }),
            Decision::Grant {
                quote_version,
                rounds,
            } => self.quote.is_some_and(|q| {
                q.version == *quote_version
                    && rounds.plan <= q.rounds.plan.missing
                    && rounds.code <= q.rounds.code.missing
                    && rounds.final_review <= q.rounds.final_review.missing
            }),
            Decision::SetLimit {
                quote_version,
                delivery_cap,
            } => self.quote.is_some_and(|q| {
                q.version == *quote_version && q.delivery_cap.is_none_or(|cap| *delivery_cap > cap)
            }),
            Decision::Link {
                changed_scope,
                replay,
                revisions,
                quote_version,
            } => {
                *changed_scope == self.changed_scope
                    && *quote_version == self.quote.map(|q| q.version)
                    && self.replay_options.contains(replay)
                    && self
                        .comparison
                        .is_some_and(|c| c.original.iter().map(|r| &r.commit).eq(revisions))
            }
            Decision::CancelLink { link_id } => self
                .replacement
                .as_ref()
                .is_some_and(|r| r.link_id == link_id),
            Decision::RecordIntegration { inspection_id } => self
                .inspection
                .as_ref()
                .is_some_and(|i| !i.recorded && i.operation_id == inspection_id),
        }
    }

    pub(crate) fn view(self, query: &Query, receipt: Option<Receipt>) -> Result<View<'a>> {
        ensure!(
            self.target == &query.target
                && receipt.as_ref().is_none_or(|r| {
                    query.lookup_id.as_ref() == Some(&r.request.operation_id)
                        && r.request.target.project_id == self.target.project_id
                        && r.request.target.task_id == self.target.task_id
                        && r.request.target.attempt_id == self.target.attempt_id
                }),
            "Check the saved request for this task."
        );
        Ok(View {
            kind: Kind::TargetReview,
            authorization: self.authorization()?,
            report: self,
            receipt,
        })
    }
}

impl Command {
    pub(crate) fn request_hash(&self) -> Result<String> {
        json_hash(&(COMMAND, self))
    }

    // The service must rebuild the report from current evidence and authority.
    pub(crate) fn require_current(&self, report: &Report<'_>) -> Result<()> {
        ensure!(
            &self.target == report.target
                && self.proposal_id.as_deref() == report.proposal_id
                && self.authorization == report.authorization()?
                && report.permits(&self.decision),
            "Refresh target changes and review the current decision."
        );
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub request: Command,
    pub state: OperationState,
    pub reason: Option<Reason>,
}

impl Receipt {
    pub(crate) fn read(json: &str) -> Result<Self> {
        ensure!(json.len() <= 20 * 1024, "Target receipt is too large.");
        let receipt: Self = serde_json::from_str(json)
            .map_err(|_| anyhow::anyhow!("Invalid saved target receipt."))?;
        ensure!(
            serde_json::to_value(&receipt)? == serde_json::from_str::<Value>(json)?,
            "Incomplete saved target receipt."
        );
        command(COMMAND, &serde_json::to_value(&receipt.request)?)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "11111111-1111-4111-8111-111111111111";
    const PRIOR: &str = "22222222-2222-4222-8222-222222222222";

    fn scope() -> Value {
        json!({"project_id":"project","task_id":"task","attempt_id":"attempt","task_version":3})
    }

    #[test]
    fn passive_target_query_needs_no_candidate_or_workspace() -> Result<()> {
        let mut body = json!({"kind":"target_review","target":scope(),"lookup_id":null});
        body["target"]["attempt_id"] = Value::Null;
        assert!(query(QUERY, &body)?.target.attempt_id.is_none());
        assert!(query(COMMAND, &body).is_err());
        body["live"] = true.into();
        assert!(query(QUERY, &body).is_err());
        body.as_object_mut().unwrap().remove("live");
        body.as_object_mut().unwrap().remove("lookup_id");
        assert!(query(QUERY, &body).is_err());
        Ok(())
    }

    #[test]
    fn target_command_rejects_mixed_decisions_and_unbound_actions() -> Result<()> {
        let mut body = json!({
            "kind":"target_review","target":scope(),"operation_id":ID,
            "authorization":"a".repeat(64),"proposal_id":PRIOR,
            "decision":{"action":"grant","quote_version":1,
                "rounds":{"plan":0,"code":1,"final_review":0}}
        });
        let grant = command(COMMAND, &body)?;
        assert_eq!(grant.decision.action(), Action::Grant);
        assert!(command(QUERY, &body).is_err());
        for invalid in [
            json!({"action":"grant","quote_version":1,"rounds":{"plan":0,"code":0,"final_review":0}}),
            json!({"action":"set_limit","quote_version":1,"delivery_cap":-1}),
            json!({"action":"verify","live":true}),
            json!({"action":"release_hold","hold_id":PRIOR}),
            json!({"action":"release_hold","manual":true}),
            json!({"action":"stop","stops_operation_id":ID}),
            json!({"action":"link","changed_scope":true,"quote_version":1,"replay":"repair",
                "revisions":["a".repeat(40),"a".repeat(40)]}),
            json!({"action":"start"}),
        ] {
            body["decision"] = invalid;
            assert!(command(COMMAND, &body).is_err());
        }
        body["decision"] = json!({"action":"hold"});
        assert_ne!(
            grant.request_hash()?,
            command(COMMAND, &body)?.request_hash()?
        );
        body["proposal_id"] = Value::Null;
        assert!(command(COMMAND, &body).is_err());
        body["decision"] = json!({"action":"release_hold"});
        assert!(command(COMMAND, &body).is_err());
        Ok(())
    }

    fn idle(target: &Scope) -> Report<'_> {
        Report {
            target,
            stage: Stage::Idle,
            reason: None,
            actions: &[Choice {
                action: Action::Compare,
                blocked: None,
            }],
            live_blocked: Some(Reason::CheckRemote),
            active_operation_id: None,
            proposal_id: Some(PRIOR),
            hold_id: None,
            approval_id: None,
            observed: None,
            checkpoint: None,
            commands: None,
            selected_input: None,
            comparison: None,
            evidence: None,
            quote: None,
            changed_scope: false,
            replay_options: &[],
            replacement: None,
            inspection: None,
        }
    }

    #[test]
    fn release_authorization_expires_when_the_same_proposal_is_held_again() -> Result<()> {
        let target: Scope = serde_json::from_value(scope())?;
        let mut point = super::super::tests::checkpoint();
        point.target.local.clone_from(&point.source.base);
        let mut report = idle(&target);
        report.stage = Stage::Held;
        report.checkpoint = Some(&point);
        report.actions = &[Choice {
            action: Action::ReleaseHold,
            blocked: None,
        }];
        report.hold_id = Some("33333333-3333-4333-8333-333333333333");
        let release = command(
            COMMAND,
            &json!({
                "kind":"target_review","target":target,"operation_id":ID,
                "authorization":report.authorization()?,"proposal_id":PRIOR,
                "decision":{"action":"release_hold"}
            }),
        )?;
        release.require_current(&report)?;
        let visible = serde_json::to_value(&report)?;
        assert!(visible.get("hold_id").is_none());
        report.hold_id = Some("44444444-4444-4444-8444-444444444444");
        assert_eq!(visible, serde_json::to_value(&report)?);
        assert!(release.require_current(&report).is_err());
        report.hold_id = None;
        assert!(!report.permits(&release.decision));
        Ok(())
    }

    #[test]
    fn verification_authorization_requires_the_displayed_plan() -> Result<()> {
        let mut point = super::super::tests::checkpoint();
        point.checks.push(SelectedCheck {
            id: "compare".into(),
            input_hash: "f".repeat(64),
        });
        let target: Scope = serde_json::from_value(scope())?;
        let mut report = idle(&target);
        report.checkpoint = Some(&point);
        report.actions = &[Choice {
            action: Action::Verify,
            blocked: None,
        }];
        assert!(report.authorization().is_err());
        let specs = [CheckSpec {
            executable: "/usr/bin/cmp".into(),
            arguments: vec!["caller".into(), "api".into()],
            timeout_seconds: 5,
            suite_version: 1,
            cwd: ".".into(),
        }];
        let mut changed = specs.clone();
        changed[0].arguments.reverse();
        report.commands = Some(Commands {
            configuration: &point.configuration_hash,
            checks: &point.checks,
            specs: &specs,
        });
        let expected = report.authorization()?;
        assert_eq!(serde_json::to_value(&report)?["commands"], json!(specs));
        report.commands.as_mut().unwrap().specs = &changed;
        assert_ne!(expected, report.authorization()?);
        report.commands.as_mut().unwrap().checks = &[];
        assert!(report.authorization().is_err());
        Ok(())
    }

    #[test]
    fn target_authorization_binds_prior_state_and_receipt_to_request() -> Result<()> {
        let q = query(
            QUERY,
            &json!({"kind":"target_review","target":scope(),"lookup_id":ID}),
        )?;
        let mut report = idle(&q.target);
        let mut body = json!({
            "kind":"target_review","target":scope(),"operation_id":ID,
            "authorization":report.authorization()?,"proposal_id":PRIOR,
            "decision":{"action":"compare","live":true}
        });
        assert!(command(COMMAND, &body)?.require_current(&report).is_err());
        body["decision"]["live"] = false.into();
        let request = command(COMMAND, &body)?;
        request.require_current(&report)?;
        report.approval_id = Some("33333333-3333-4333-8333-333333333333");
        assert!(request.require_current(&report).is_err());
        let receipt = Receipt {
            request,
            state: OperationState::Interrupted,
            reason: Some(Reason::CheckStatus),
        };
        let view = serde_json::to_value(report.view(&q, Some(receipt))?)?;
        assert_eq!(view["report"]["commands"], json!([]));
        assert_eq!(view["report"]["selected_input"], Value::Null);
        let mut stored = view["receipt"].clone();
        assert_eq!(Receipt::read(&stored.to_string())?.request.operation_id, ID);
        stored["request"]["authorization"] = "bad".into();
        assert!(Receipt::read(&stored.to_string()).is_err());
        assert_eq!(view["receipt"]["request"], body);
        assert_eq!(view["receipt"]["state"], "interrupted");
        Ok(())
    }
}
