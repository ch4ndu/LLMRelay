use super::*;
use checkpoint::Ready;
use model::{Grant, Remote};

#[derive(Debug)]
struct RemoteChanged;

impl std::fmt::Display for RemoteChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Refresh both remote branches.")
    }
}

fn original(saved: &Saved) -> evidence::Saved<'_> {
    evidence::Saved {
        point: saved.point(),
        comparison: saved.comparison(),
        commands: saved.commands(),
    }
}

struct Worker<'a> {
    app: &'a Application,
    db: &'a Connection,
    command: &'a Command,
    ready: &'a Ready,
}

impl Worker<'_> {
    fn allowed(&self) -> bool {
        enabled(self.app) && matches!(history::stopped(self.db, self.command), Ok(false))
    }

    fn remote(&self, point: &model::Checkpoint) -> Result<Remote> {
        integration::remote(self.app, self.db, self.ready, point, &|| self.allowed())
            .context(RemoteChanged)
    }

    fn refresh(&self, point: &model::Checkpoint) -> Result<Option<Remote>> {
        ensure!(self.allowed(), REFRESH);
        let Some(previous) = &point.target.remote else {
            return Ok(None);
        };
        let now = self.remote(point)?;
        (&now == previous).then_some(()).context(RemoteChanged)?;
        Ok(Some(now))
    }

    fn recheck(&self, prepared: &evidence::Prepared) -> Result<()> {
        let live = self.refresh(&prepared.checkpoint)?;
        evidence::recheck(
            self.db,
            &self.app.store.compatibility_bundles,
            &self.app.paths,
            self.ready,
            prepared,
            live.as_ref(),
        )
    }

    fn authorize(&self, db: &Connection, point: &model::Checkpoint) -> Result<()> {
        ensure!(
            enabled(self.app) && !history::stopped(db, self.command)?,
            REFRESH
        );
        checkpoint::revalidate(db, self.ready, self.command, point)?;
        if matches!(
            self.command.decision,
            Decision::Verify {} | Decision::Approve { .. }
        ) {
            ensure!(
                !crate::scheduler::run_controls::checks_held(db, &point.source.attempt_id)?,
                REFRESH
            );
        }
        Ok(())
    }

    fn verify(&self, prepared: &evidence::Prepared) -> Result<Receipt> {
        let request = verify::Request {
            command: self.command,
            checkpoint: &prepared.checkpoint,
        };
        let files = prepared.checkout.as_ref().context(REFRESH)?.files();
        verify::run(
            self.db,
            &request,
            files,
            || self.allowed(),
            || self.recheck(prepared),
            |tx| self.authorize(tx, request.checkpoint),
            |tx, result| history::record_verification(tx, self.command, result),
        )?;
        Ok(history::matching(self.db, self.command)?
            .context(REFRESH)?
            .receipt)
    }

    fn settle(
        &self,
        point: &model::Checkpoint,
        effect: impl FnOnce(&Transaction<'_>) -> Result<Option<Proof>>,
    ) -> Result<Receipt> {
        let tx = Transaction::new_unchecked(self.db, TransactionBehavior::Immediate)?;
        self.authorize(&tx, point)?;
        let proof = effect(&tx)?;
        ensure!(enabled(self.app), REFRESH);
        let receipt = history::finish(&tx, self.command, State::Applied, None, proof.as_ref())?;
        if matches!(receipt.request.decision, Decision::ReleaseHold {}) {
            // The gate must see the release, but a stale ref must roll it back.
            use super::super::gate;
            gate::ordinary(&tx, &point.source.attempt_id, gate::Step::FreshWork)?;
        }
        if self.ready.active_access && matches!(receipt.request.decision, Decision::Link { .. }) {
            successor::grant::end(&tx, &receipt.request.operation_id, point)?;
        }
        if matches!(receipt.request.decision, Decision::RecordIntegration { .. }) {
            crate::delivery::reconcile::release_local(&tx, &receipt)?;
        }
        tx.commit()?;
        Ok(receipt)
    }

    fn compare(&self, live: bool) -> Result<Receipt> {
        let paths = &self.app.paths;
        let bundles = &self.app.store.compatibility_bundles;
        let remote = if live {
            Some(self.remote(&evidence::observe(
                self.db, bundles, paths, self.ready, None,
            )?)?)
        } else {
            None
        };
        let prepared = evidence::prepare(
            self.db,
            bundles,
            paths,
            self.ready,
            self.command,
            remote.as_ref(),
            None,
        )?;
        self.recheck(&prepared)?;
        let saved = Saved::capture(
            prepared.checkpoint,
            prepared.comparison,
            prepared.plan.as_ref(),
        )?
        .with_review(self.ready);
        let tx = Transaction::new_unchecked(self.db, TransactionBehavior::Immediate)?;
        self.authorize(&tx, saved.point())?;
        let proof = Proof::Comparison(Box::new(saved));
        let receipt = history::finish(&tx, self.command, State::Applied, None, Some(&proof))?;
        tx.commit()?;
        Ok(receipt)
    }

    fn integration(
        &self,
        saved: &Saved,
        prior: Option<&integration::Inspection>,
    ) -> Result<Receipt> {
        let recording = matches!(self.command.decision, Decision::RecordIntegration { .. });
        let inspected = integration::inspect(
            self.app,
            self.db,
            self.ready,
            self.command,
            original(saved),
            if recording {
                Some(prior.context(REFRESH)?)
            } else {
                None
            },
        )?;
        self.settle(saved.point(), |tx| {
            if recording {
                ensure!(
                    crate::delivery::reconcile::can_record_local(tx, &self.command.target.task_id)?,
                    "Check GitHub and confirm the outstanding publication before recording locally."
                );
            }
            let proposal = self.command.proposal_id.as_deref().context(REFRESH)?;
            let decision = history::latest(
                tx,
                &self.command.target,
                proposal,
                history::Latest::Decision,
            )?
            .context(REFRESH)?
            .receipt;
            ensure!(
                decision.state == State::Applied
                    && matches!(decision.request.decision, Decision::Approve { .. }),
                REFRESH
            );
            Ok(Some(if recording {
                Proof::Recorded(Box::new(inspected))
            } else {
                Proof::Inspection(Box::new(inspected))
            }))
        })
    }

    fn link(&self, saved: &Saved, work: &report::Work) -> Result<Receipt> {
        let point = saved.point();
        let remote = self.refresh(point)?;
        let prepared = successor::prepare(
            self.app,
            self.db,
            self.ready,
            self.command,
            saved,
            remote.as_ref(),
        )?;
        self.refresh(point)?;
        self.settle(point, |tx| {
            if self.ready.trip {
                let expected = work.quote.as_ref().context(REFRESH)?;
                ensure!(
                    capacity::quote(tx, &expected.proposal_id, work.next())?.as_ref()
                        == Some(expected),
                    REFRESH
                );
            }
            let replay = successor::link(tx, self.ready, self.command, saved, prepared)?;
            Ok(Some(Proof::Replay(replay)))
        })
    }

    fn decide(&self, saved: &Saved, work: &report::Work) -> Result<Receipt> {
        let point = saved.point();
        if work.held {
            successor::check_held(self.db, self.command, saved)?;
        }
        let remote = self.refresh(point)?;
        let prepared = evidence::prepare(
            self.db,
            &self.app.store.compatibility_bundles,
            &self.app.paths,
            self.ready,
            self.command,
            remote.as_ref(),
            Some(original(saved)),
        )?;
        if matches!(self.command.decision, Decision::Verify {}) {
            return self.verify(&prepared);
        }
        self.recheck(&prepared)?;
        self.settle(point, |tx| {
            let grant = match &self.command.decision {
                Decision::Approve { .. } => return Ok(None),
                Decision::ReleaseHold {} => {
                    let hold = history::active_hold(tx, &self.command.target)?.context(REFRESH)?;
                    ensure!(work.hold_id.as_ref() == Some(&hold.operation_id), REFRESH);
                    return Ok(None);
                }
                Decision::Grant { rounds, .. } => Grant::Add(*rounds),
                Decision::SetLimit { delivery_cap, .. } => Grant::SetLimit(*delivery_cap),
                _ => anyhow::bail!(REFRESH),
            };
            if work.held {
                successor::check_held(tx, self.command, saved)?;
            }
            let quote = work.quote.as_ref().context(REFRESH)?;
            capacity::grant(tx, &self.command.operation_id, quote, work.next(), grant)?;
            Ok(None)
        })
    }
}

pub(super) fn apply(
    app: &Application,
    db: &Connection,
    command: &Command,
    work: report::Work,
) -> Result<Receipt> {
    ensure!(enabled(app), REFRESH);
    app.store.require_execution_unheld("Target review")?;
    let saved = work.saved.as_deref();
    if let Decision::CancelLink { .. } = command.decision {
        let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
        ensure!(work.held && enabled(app), REFRESH);
        successor::cancel(&tx, command, saved.context(REFRESH)?)?;
        let receipt = history::finish(&tx, command, State::Applied, None, None)?;
        tx.commit()?;
        return Ok(receipt);
    }
    let ready = work.ready.as_deref().context(REFRESH)?;
    let worker = Worker {
        app,
        db,
        command,
        ready,
    };
    ensure!(worker.allowed(), REFRESH);
    match command.decision {
        Decision::Compare { live } => worker.compare(live),
        Decision::Hold {} => worker.settle(saved.context(REFRESH)?.point(), |_| Ok(None)),
        Decision::InspectIntegration {} | Decision::RecordIntegration { .. } => {
            worker.integration(saved.context(REFRESH)?, work.inspection.as_deref())
        }
        Decision::Link { .. } => worker.link(saved.context(REFRESH)?, &work),
        Decision::Approve { .. }
        | Decision::ReleaseHold {}
        | Decision::Grant { .. }
        | Decision::SetLimit { .. }
        | Decision::Verify {} => worker.decide(saved.context(REFRESH)?, &work),
        Decision::CancelLink { .. } | Decision::Stop { .. } => anyhow::bail!(REFRESH),
    }
}

pub(super) fn failure(command: &Command, error: &anyhow::Error) -> Reason {
    if error.is::<RemoteChanged>() {
        return Reason::CheckRemote;
    }
    match command.decision {
        Decision::CancelLink { .. } => Reason::ReviewReplacement,
        Decision::InspectIntegration {} | Decision::RecordIntegration { .. } => {
            Reason::InspectResult
        }
        Decision::Verify {} | Decision::Approve { .. } => Reason::ChangedInputs,
        _ => Reason::RefreshComparison,
    }
}
