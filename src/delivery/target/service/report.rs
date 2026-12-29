use super::*;
use checkpoint::{Eligibility, Ready};
use history::Latest;
use model::{Action, CheckOutcome, Observation, Quote, Verdict};
use wire::{Choice, ReplayKind, Report, Stage};

#[derive(Default)]
pub(super) struct Work {
    pub ready: Option<Box<Ready>>,
    pub saved: Option<Box<Saved>>,
    pub inspection: Option<Box<integration::Inspection>>,
    pub quote: Option<Quote>,
    pub hold_id: Option<String>,
    pub changed_scope: bool,
    pub held: bool,
}

impl Work {
    pub(super) fn next(&self) -> capacity::Next {
        capacity::Next::LinkedTask
    }
}

pub(super) struct Snapshot {
    stage: Stage,
    reason: Option<Reason>,
    actions: Vec<Choice>,
    active: Option<String>,
    proposal: Option<String>,
    approval: Option<String>,
    verification: Option<model::Verification>,
    saved_input: Option<crate::workspace::overlay::Input>,
    replay: Vec<ReplayKind>,
    replacement: Option<successor::Active>,
    work: Work,
}

impl Snapshot {
    pub(super) fn blocked(reason: Reason) -> Self {
        Self {
            stage: match reason {
                Reason::WaitForRound
                | Reason::PauseNow
                | Reason::ClosePane
                | Reason::ResolveRequest => Stage::Busy,
                _ => Stage::Unavailable,
            },
            reason: Some(reason),
            actions: Vec::new(),
            active: None,
            proposal: None,
            approval: None,
            verification: None,
            saved_input: None,
            replay: Vec::new(),
            replacement: None,
            work: Work::default(),
        }
    }

    fn recorded(db: &Connection, record: integration::Recorded) -> Result<Self> {
        let saved_input = if record.point().selected_input_hash.is_some() {
            crate::workspace::reservation::input(db, &record.point().source.task_id)?
        } else {
            None
        };
        Ok(Self {
            stage: Stage::Success,
            reason: None,
            actions: Vec::new(),
            active: None,
            proposal: Some(record.proposal_id),
            approval: Some(record.approval_id),
            verification: Some(record.verification),
            saved_input,
            replay: Vec::new(),
            replacement: None,
            work: Work {
                changed_scope: !record.saved.comparison().affected_inputs.is_empty(),
                saved: Some(record.saved),
                inspection: Some(record.inspection),
                ..Work::default()
            },
        })
    }

    fn offer(&mut self, action: Action, blocked: Option<Reason>) {
        self.actions.push(Choice { action, blocked });
    }

    fn present<T>(
        self,
        scope: &Scope,
        consume: impl FnOnce(Report<'_>) -> Result<T>,
    ) -> Result<(T, Work)> {
        let work = self.work;
        let saved = work.saved.as_deref();
        let ready = work.ready.as_deref();
        let inspection = work.inspection.as_ref().map(|i| i.view());
        let report = Report {
            target: scope,
            stage: self.stage,
            reason: self.reason,
            actions: &self.actions,
            live_blocked: (!ready.is_some_and(|r| r.remote_available)
                && !inspection.as_ref().is_some_and(|i| i.recorded))
            .then_some(Reason::CheckRemote),
            active_operation_id: self.active.as_deref(),
            proposal_id: self.proposal.as_deref(),
            hold_id: work.hold_id.as_deref(),
            approval_id: self.approval.as_deref(),
            observed: None,
            checkpoint: saved.map(Saved::point),
            commands: saved.and_then(wire::Commands::restored),
            selected_input: saved
                .and_then(|_| ready?.selected.as_ref())
                .or(self.saved_input.as_ref()),
            comparison: saved.map(Saved::comparison),
            evidence: self.verification.as_ref().map(|v| wire::Evidence {
                verification_id: &v.operation_id,
                outcome: v.outcome,
                manual_required: v.outcome == CheckOutcome::NoChecks,
            }),
            quote: work.quote.as_ref(),
            changed_scope: work.changed_scope,
            replay_options: &self.replay,
            replacement: self.replacement.as_ref().map(|link| wire::Replacement {
                link_id: &link.link_id,
                successor_task_id: &link.successor_task_id,
                replay: &link.replay,
            }),
            inspection,
        };
        Ok((consume(report)?, work))
    }

    pub(super) fn view(self, query: &Query, receipt: Option<Receipt>) -> Result<Value> {
        self.present(&query.target, |r| {
            Ok(serde_json::to_value(r.view(query, receipt)?)?)
        })
        .map(|(value, _)| value)
    }

    pub(super) fn authorize(self, command: &Command) -> Result<Work> {
        self.present(&command.target, |r| command.require_current(&r))
            .map(|(_, work)| work)
    }

    fn pending(db: &Connection, receipt: Receipt) -> Result<Self> {
        let mut view = Self::blocked(Reason::CheckStatus);
        let c = receipt.request;
        view.stage = if receipt.state == State::Pending {
            if matches!(
                c.decision,
                Decision::Compare { .. } | Decision::Verify {} | Decision::InspectIntegration {}
            ) && !history::stopped(db, &c)?
            {
                view.offer(Action::Stop, None);
            }
            Stage::Pending
        } else {
            Stage::Uncertain
        };
        view.active = Some(c.operation_id);
        view.proposal = c.proposal_id;
        Ok(view)
    }

    fn results(&mut self, db: &Connection, scope: &Scope, id: &str) -> Result<()> {
        let latest = |which| history::latest(db, scope, id, which);
        if let Some(entry) = latest(Latest::Verification)? {
            let receipt = entry.receipt;
            self.reason = receipt.reason;
            if receipt.state == State::Applied {
                let Proof::Verification(v) =
                    history::evidence(db, scope, &receipt.request.operation_id)?
                else {
                    anyhow::bail!(REFRESH)
                };
                self.verification = Some(v);
            }
        }
        self.approval = latest(Latest::Decision)?
            .filter(|e| e.receipt.state == State::Applied)
            .and_then(|entry| {
                let c = entry.receipt.request;
                let Decision::Approve {
                    verification_id,
                    manual,
                } = c.decision
                else {
                    return None;
                };
                let v = self.verification.as_ref()?;
                (v.operation_id == verification_id
                    && matches!(
                        (v.outcome, manual),
                        (CheckOutcome::Passed, false) | (CheckOutcome::NoChecks, true)
                    ))
                .then_some(c.operation_id)
            });
        if self.approval.is_some() {
            self.stage = Stage::Success;
            self.reason = None;
            // Only the completed-claim path can display an applied recording.
            ensure!(
                !latest(Latest::Recording)?.is_some_and(|e| e.receipt.state == State::Applied),
                REFRESH
            );
            if let Some(entry) =
                latest(Latest::Inspection)?.filter(|e| e.receipt.state == State::Applied)
            {
                let proof = history::evidence(db, scope, &entry.receipt.request.operation_id)?;
                let Proof::Inspection(i) = proof else {
                    anyhow::bail!(REFRESH)
                };
                self.work.inspection = Some(i);
            }
        }
        Ok(())
    }

    fn allowances(&mut self, db: &Connection, scope: &Scope, id: &str) {
        let Ok(Some(quote)) = capacity::quote(db, id, self.work.next()) else {
            self.reason = Some(Reason::CheckStatus);
            return;
        };
        if quote.version != scope.task_version || quote.proposal_id != id {
            self.reason = Some(Reason::RefreshComparison);
            return;
        }
        if quote.missing() != model::Rounds::default() {
            self.offer(Action::Grant, None);
            self.reason = Some(Reason::AddRounds);
        } else if quote.missing_total > 0 {
            self.reason = Some(Reason::RaiseLimit);
        }
        self.offer(Action::SetLimit, None);
        self.work.quote = Some(quote);
    }
}

pub(super) fn visible_comparison(
    db: &Connection,
    scope: &Scope,
) -> Result<Option<(String, Box<Saved>)>> {
    let Some((id, saved)) = history::latest_comparison(db, scope)? else {
        return Ok(None);
    };
    let current = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM target_bound_sources WHERE proposal_id=?1)",
        [&id],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(current.then_some((id, saved)))
}

pub(super) fn read(db: &Connection, scope: &Scope, live: Option<&BundleSet>) -> Result<Snapshot> {
    if let Some(entry) = history::active(db, scope)? {
        return Snapshot::pending(db, entry.receipt);
    }
    let Some(bundles) = live else {
        return Ok(Snapshot::blocked(Reason::CheckStatus));
    };
    if !super::super::installed(db)? || crate::workflow::start::restore_held(db)? {
        return Ok(Snapshot::blocked(Reason::CheckStatus));
    }
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND project_id=?2 AND version=?3 AND archived_at IS NULL)",
        rusqlite::params![scope.task_id, scope.project_id, scope.task_version], |r| r.get::<_, bool>(0),
    )? {
        return Ok(Snapshot::blocked(Reason::RefreshComparison));
    }
    if scope.attempt_id.is_none() {
        return Ok(Snapshot::blocked(Reason::ReviewSetup));
    }
    if let Some(link) = successor::active(db, scope)? {
        return replacement(db, scope, link, history::latest_comparison(db, scope)?);
    }
    if let Some(record) = integration::recorded(db, scope)? {
        return Snapshot::recorded(db, record);
    }
    let ready = match checkpoint::read(db, scope, None)? {
        Eligibility::Blocked(reason) => {
            let mut view = Snapshot::blocked(reason);
            if let Some((id, saved)) = visible_comparison(db, scope)? {
                view.proposal = Some(id);
                view.work.saved = Some(saved);
            }
            return Ok(view);
        }
        Eligibility::Ready(ready) => ready,
    };
    let mut view = Snapshot::blocked(Reason::RefreshComparison);
    let hold = history::active_hold(db, scope)?;
    view.stage = if ready.paused || ready.source.prior_hold.is_some() || hold.is_some() {
        Stage::Held
    } else {
        Stage::Idle
    };
    view.offer(Action::Compare, None);
    if let Some((id, saved)) = history::latest_comparison(db, scope)? {
        view.proposal = Some(id.clone());
        let mut source = ready.source.clone();
        source.task_version = saved.point().source.task_version;
        if source == saved.point().source
            && saved.matches_review(&ready)
            && ready.branch == saved.point().target.branch
            && ready
                .selected
                .as_ref()
                .map(crate::store::json_hash)
                .transpose()?
                == saved.point().selected_input_hash
            && super::super::current(db, saved.point())?.as_ref() == Some(&id)
        {
            view.reason = None;
            view.results(db, scope, &id)?;
            if let Some(hold) = hold {
                if ready.trip && history::releasable(db, &hold, &id, &saved)? {
                    view.work.hold_id = Some(hold.operation_id);
                }
            }
            choices(db, scope, &mut view, &id, &ready, &saved, bundles)?;
            view.work.saved = Some(saved);
        }
    } else if let Some(last) = history::last_comparison(db, scope)? {
        view.reason = last.receipt.reason.or(view.reason);
    }
    view.work.ready = Some(ready);
    Ok(view)
}

fn replacement(
    db: &Connection,
    scope: &Scope,
    link: successor::Active,
    latest: Option<(String, Box<Saved>)>,
) -> Result<Snapshot> {
    let mut view = Snapshot::blocked(Reason::ReviewReplacement);
    view.stage = Stage::Replacement;
    if let Some((id, saved)) = latest {
        let entry = history::lookup(db, scope, &link.link_id)?.context(REFRESH)?;
        let Decision::Link { changed_scope, .. } = entry.receipt.request.decision else {
            anyhow::bail!(REFRESH)
        };
        ensure!(
            entry.receipt.state == State::Applied
                && entry.receipt.request.proposal_id.as_ref() == Some(&id),
            REFRESH
        );
        view.work.changed_scope = changed_scope;
        if link.held {
            view.offer(Action::CancelLink, None);
            view.work.held = true;
            if let Ok(Eligibility::Ready(ready)) = checkpoint::held(db, scope, saved.point()) {
                if ready.trip {
                    view.allowances(db, scope, &id);
                }
                view.work.ready = Some(ready);
            }
        }
        view.proposal = Some(id);
        view.work.saved = Some(saved);
    }
    view.replacement = Some(link);
    Ok(view)
}

pub(super) fn current_refs(
    db: &Connection,
    project: &str,
    point: &model::Checkpoint,
) -> Result<bool> {
    use super::super::notice;

    let identity: String = db.query_row(
        "SELECT repository_identity FROM projects WHERE id=?1",
        [project],
        |r| r.get(0),
    )?;
    let Some(common) = identity.strip_prefix("git:") else {
        return Ok(false);
    };
    let common = std::path::Path::new(common);
    let source = &point.source;
    let target = notice::observe(common, &point.target.branch);
    Ok(
        matches!(target, Ok(Observation::Commit(id)) if id == point.target.local)
            && crate::workspace::branch::require_task_head(common, &source.task_id, &source.head)
                .is_ok(),
    )
}

fn choices(
    db: &Connection,
    scope: &Scope,
    view: &mut Snapshot,
    id: &str,
    ready: &Ready,
    saved: &Saved,
    bundles: &BundleSet,
) -> Result<()> {
    let point = saved.point();
    let source = &point.source;
    let conflict = point.combined_tree.is_none();
    let needs_plan = super::super::requires_plan(db, saved)?;
    let reviewed = !needs_plan
        && !source.cleared
        && (!ready.trip
            || source
                .review
                .as_ref()
                .is_some_and(|r| r.verdict == Verdict::Approved));
    let remote_ok = point.target.remote.as_ref().is_none_or(|r| {
        matches!(&r.target, Observation::Commit(t) if *t == point.target.local)
            && match &r.head {
                Observation::Absent => !ready.published,
                Observation::Commit(h) => h == &source.head,
                Observation::Unknown => false,
            }
    });
    let unavailable = if conflict {
        Some(Reason::ReviewConflicts)
    } else if saved.commands().is_none() {
        Some(Reason::UnsupportedInputs)
    } else if crate::scheduler::run_controls::checks_held(db, &source.attempt_id)? {
        Some(Reason::ResolveRequest)
    } else {
        None
    };
    let can_verify = unavailable.is_none();
    view.offer(Action::Verify, unavailable);
    let verified = view.verification.as_ref().is_some_and(|v| match v.outcome {
        CheckOutcome::Passed => saved.commands().is_some_and(|s| !s.is_empty()),
        CheckOutcome::NoChecks => saved.commands().is_some_and(<[_]>::is_empty),
        _ => false,
    });
    if !reviewed || !remote_ok || !verified || !can_verify {
        view.approval = None;
        view.work.inspection = None;
        if matches!(view.stage, Stage::Success) {
            view.stage = Stage::Held;
            view.reason = Some(if needs_plan {
                Reason::ReviewScope
            } else {
                Reason::RefreshComparison
            });
        }
    }
    if view.work.hold_id.is_some() && remote_ok && current_refs(db, &ready.project, point)? {
        view.offer(Action::ReleaseHold, None);
    } else {
        view.offer(Action::Hold, None);
    }
    if view.approval.is_none() {
        let blocked = if !reviewed {
            Some(Reason::ReviewScope)
        } else if !remote_ok {
            Some(Reason::CheckRemote)
        } else if !verified || !can_verify {
            Some(Reason::RunChecks)
        } else {
            None
        };
        view.offer(Action::Approve, blocked);
    } else if ready.accepted {
        view.offer(Action::InspectIntegration, None);
        if view.work.inspection.is_some() {
            let settled = crate::delivery::reconcile::can_record_local(db, &scope.task_id)?;
            view.offer(
                Action::RecordIntegration,
                (!settled).then_some(Reason::ResolveRequest),
            );
        }
    }

    // A link acknowledges all affected inputs. Only a material change
    // invalidates an otherwise current review of the original task.
    view.work.changed_scope =
        conflict || !reviewed || !saved.comparison().affected_inputs.is_empty();
    if !ready.trip {
        return Ok(());
    }
    view.allowances(db, scope, id);
    let replay = successor::replay(db, ready, point);
    // A replacement for the confirmed predecessor must acknowledge both
    // revisions. It cannot authorize integration of the newer local head.
    view.work.changed_scope |=
        replay.is_ok()
            && point.target.remote.as_ref().is_some_and(
                |r| matches!(&r.head, Observation::Commit(oid) if oid != &source.head),
            );
    let block = match replay {
        Err(reason) => Some(reason),
        Ok(_) if view.work.quote.is_none() => Some(Reason::CheckStatus),
        Ok(_) if !view.work.changed_scope && view.approval.is_none() => Some(Reason::ReviewScope),
        Ok(_) if !successor::can_draft(db, ready, bundles) => Some(Reason::ReviewSetup),
        Ok(mode) => {
            view.replay.push(mode);
            None
        }
    };
    view.offer(Action::Link, block);
    Ok(())
}
