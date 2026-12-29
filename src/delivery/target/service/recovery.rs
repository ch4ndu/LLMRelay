use super::{history, Application, Connection, Result, State, Transaction, TransactionBehavior};
use crate::{
    database::InstanceLock,
    delivery::runners,
    supervisor::{boot_identity_proves_reboot, system_boot_identity},
    workflow::start::restore_held,
};
use history::{Entry, Progress};

pub(crate) fn recover(app: &Application, lock: &InstanceLock) -> Result<()> {
    lock.validate(&app.paths)?;
    let db = app.store.admission_connection()?;
    startup(&db, app.service_boot_id())
}

// Joining the control workers is necessary but a failed process inspection
// can still leave a private check alive. Do not certify a clean close then.
pub(crate) fn require_quiet(store: &crate::store::Store) -> Result<()> {
    let db = store.lock()?;
    if super::super::installed(&db)? {
        anyhow::ensure!(
            !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM target_operations
                 WHERE state IN ('pending','uncertain') AND action!='stop' AND action='verify')",
                [],
                |row| row.get::<_, bool>(0),
            )?,
            "Check the outstanding target verification before changing this workspace."
        );
    }
    Ok(())
}

// Only the locked startup path may retire pending work. A disconnected
// desktop is not evidence that its blocking worker has returned.
pub(super) fn startup(db: &Connection, boot: &str) -> Result<()> {
    if !super::super::installed(db)? || restore_held(db)? {
        return Ok(());
    }
    let ids = db
        .prepare(
            "SELECT operation_id FROM target_operations
             WHERE state IN ('pending','uncertain') AND action!='stop'",
        )?
        .query_map([], |row| {
            Ok(row
                .get_ref(0)?
                .as_str()
                .ok()
                .filter(|id| crate::delivery::operation(id))
                .map(str::to_owned))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in ids {
        let Some(id) = id else {
            tracing::warn!("A saved target operation has an invalid identifier");
            continue;
        };
        let result = history::load(db, &id).and_then(|entry| {
            if let Some(entry) = entry {
                if entry.service_boot.as_deref() != Some(boot) {
                    reconcile(db, &entry)?;
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            if !invalid_record(&error) {
                return Err(error);
            }
            tracing::warn!("A target operation needs review on its task");
        }
    }
    Ok(())
}

pub(super) fn invalid_record(error: &anyhow::Error) -> bool {
    use rusqlite::Error;
    !error.is::<std::io::Error>()
        && matches!(
            error.downcast_ref::<Error>(),
            None | Some(
                Error::InvalidColumnType(..)
                    | Error::IntegralValueOutOfRange(..)
                    | Error::FromSqlConversionFailure(..)
                    | Error::QueryReturnedNoRows
            )
        )
}

enum Worker {
    Stopped,
    Unconfirmed,
    LegacyObservation(String),
}

fn worker(entry: &Entry) -> Worker {
    match entry.progress {
        // Launching claims the suite. The first independent process needs
        // a committed check index, even before its session can be saved.
        Some(Progress::Reserved | Progress::Launching) => Worker::Stopped,
        Some(Progress::Check { session, .. }) => {
            let Ok(boot) = system_boot_identity() else {
                tracing::warn!("Cannot verify the system boot for an interrupted target check");
                return Worker::Unconfirmed;
            };
            match check_stopped(
                entry.check_boot.as_deref(),
                &boot,
                session,
                runners::session_stopped,
            ) {
                Ok(true) => return Worker::Stopped,
                Ok(false) => {}
                Err(_) => tracing::warn!("Cannot inspect an interrupted target check"),
            }
            // A reboot after this observation can prove exit even if the
            // legacy marker lacks the original boot and the session.
            if entry.check_boot.is_none() {
                Worker::LegacyObservation(boot)
            } else {
                Worker::Unconfirmed
            }
        }
        None => Worker::Unconfirmed,
    }
}

pub(super) fn check_stopped(
    recorded: Option<&str>,
    current: &str,
    session: Option<i32>,
    inspect: impl FnOnce(i32) -> Result<bool>,
) -> Result<bool> {
    if let Some(boot) = recorded {
        if boot != current {
            return Ok(boot_identity_proves_reboot(boot, current));
        }
    }
    session.map_or(Ok(false), inspect)
}

// An explicit status lookup can finish an uncertain check, never a pending
// worker. Inspect the session before taking the writer, then compare the
// exact marker again. No lookup is authority to start another operation.
pub(super) fn check_status(app: &Application, reader: &Connection, entry: &Entry) -> Result<()> {
    if entry.receipt.state == State::Uncertain && !restore_held(reader)? {
        let db = app.store.admission_connection()?;
        reconcile(&db, entry)?;
    }
    Ok(())
}

pub(super) fn reconcile(db: &Connection, entry: &Entry) -> Result<()> {
    let observation = worker(entry);
    if matches!(observation, Worker::Unconfirmed) && entry.receipt.state == State::Uncertain {
        return Ok(());
    }
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if restore_held(&tx)? {
        return Ok(());
    }
    match observation {
        Worker::Stopped => {
            history::interrupt(&tx, entry)?;
        }
        Worker::Unconfirmed => history::mark_uncertain(&tx, entry, None)?,
        Worker::LegacyObservation(boot) => history::mark_uncertain(&tx, entry, Some(&boot))?,
    }
    tx.commit()?;
    Ok(())
}
