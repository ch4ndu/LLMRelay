use serde::Serialize;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static RECORDER: OnceLock<Recorder> = OnceLock::new();
const DETAIL_LIMIT: usize = 4096;

// Keep the dense counter indexes and the only exportable labels in sync.
macro_rules! labels {
    ($name:ident { $($label:ident),+ $(,)? }) => {
        #[derive(Clone, Copy, PartialEq, Eq, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum $name { $($label),+ }

        impl $name {
            const ALL: &'static [Self] = &[$(Self::$label),+];
        }
    };
}

labels!(Stage {
    ConnectionAdmission,
    DesktopFrame,
    DesktopStopFrame,
    SharedStatusFrame,
    CliFrame,
    CliStopFrame,
    AttachmentFrame,
    ServiceStopFrame,
    ServiceDrainFrame,
    DesktopPrePermit,
    DesktopPostPermit,
    SharedStatusPermit,
    CliPermit,
    AttachmentPermit,
    ServicePermit,
    RoleSourcePermit,
    RolePeerPermit,
    PhoneLocalPermit,
    PhoneGlobalPermit,
    PhoneResponse,
    StoreLock,
    PauseNowReceiptLock,
    PauseNowTransactionLock,
    CancelReceiptLock,
    CancelTransactionLock,
    PauseNow,
    Cancel,
    PhonePauseAfterRole,
    PhoneCommand,
    HumanCommand,
    PauseNowImmediate,
    CancelImmediate,
    PhonePauseImmediate,
    PhoneImmediate,
    HumanImmediate,
    PauseNowCommit,
    CancelCommit,
    PhonePauseCommit,
    PhoneCommit,
    HumanCommit,
    SessionInterrupt,
    SessionExit,
    ConnectionInventory,
    ConnectionPid,
    DesktopPreInventory,
    DesktopPostInventory,
    ServiceInventory,
    ServicePid,
    ChatInventory,
    ChatPid,
    CmuxInventory,
    CmuxPid,
    RoleInventory,
    RolePid,
    ReconcileInventory,
    SessionInventory,
    SessionPid,
    RecoveryInventory,
    RecoveryPid,
    CheckInventory,
    CheckPid,
    ResourceInventory,
    OtherInventory,
    OtherPid,
    PeerMismatch,
    RoleMismatch,
    SessionMismatch,
    CheckMismatch,
    ResourceMismatch,
});

labels!(Outcome {
    Ok,
    Failed,
    Busy,
    Refused,
    ErrorReply,
    WriteFailed,
    Replay,
    Repeated,
    SignalFailed,
    Unchanged,
    Mismatch,
    Unknown,
});

struct Recorder {
    origin: Instant,
    active: AtomicBool,
    in_flight: AtomicU64,
    series: Vec<Series>,
}

#[derive(Clone, Copy, Serialize)]
struct Event {
    start_us: u64,
    end_us: u64,
    outcome: Outcome,
}

#[derive(Serialize)]
struct Series {
    stage: Stage,
    counts: Vec<(Outcome, AtomicU64)>,
    total_us: AtomicU64,
    max_us: AtomicU64,
    over_20000_us: AtomicU64,
    overflow: AtomicU64,
    contended: AtomicU64,
    events: Mutex<Vec<Event>>,
}

impl Series {
    fn new(stage: Stage) -> Self {
        let capacity = if stage == Stage::StoreLock {
            0
        } else {
            DETAIL_LIMIT
        };
        Self {
            stage,
            counts: Outcome::ALL
                .iter()
                .map(|&outcome| (outcome, AtomicU64::new(0)))
                .collect(),
            total_us: AtomicU64::new(0),
            max_us: AtomicU64::new(0),
            over_20000_us: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            contended: AtomicU64::new(0),
            events: Mutex::new(Vec::with_capacity(capacity)),
        }
    }

    fn record(&self, event: Event) {
        let elapsed = event.end_us.saturating_sub(event.start_us);
        self.counts[event.outcome as usize]
            .1
            .fetch_add(1, Ordering::Relaxed);
        self.total_us.fetch_add(elapsed, Ordering::Relaxed);
        self.max_us.fetch_max(elapsed, Ordering::Relaxed);
        if elapsed > 20_000 {
            self.over_20000_us.fetch_add(1, Ordering::Relaxed);
        }
        if self.stage == Stage::StoreLock {
            return;
        }
        // A busy scan cannot displace an interrupt, commit or exit.
        match self.events.try_lock() {
            Ok(mut events) if events.len() < DETAIL_LIMIT => events.push(event),
            Ok(_) => {
                self.overflow.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.contended.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub(crate) fn enable_foreground() {
    if std::env::var_os("AGENTPANE_BASELINE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        RECORDER.get_or_init(|| Recorder {
            series: Stage::ALL.iter().copied().map(Series::new).collect(),
            origin: Instant::now(),
            active: AtomicBool::new(true),
            in_flight: AtomicU64::new(0),
        });
    }
}

impl Recorder {
    fn now_us(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }
}

pub(crate) struct Timer {
    pub(crate) stage: Stage,
    started: Option<(&'static Recorder, u64)>,
}

impl Stage {
    pub(crate) fn start(self) -> Timer {
        let started = RECORDER.get().and_then(|recorder| {
            recorder.in_flight.fetch_add(1, Ordering::SeqCst);
            if recorder.active.load(Ordering::SeqCst) {
                Some((recorder, recorder.now_us()))
            } else {
                recorder.in_flight.fetch_sub(1, Ordering::SeqCst);
                None
            }
        });
        Timer {
            stage: self,
            started,
        }
    }
}

impl Timer {
    pub(crate) fn enabled(&self) -> bool {
        self.started.is_some()
    }

    pub(crate) fn refused<E>(self, write: Result<bool, E>) -> Result<(), E> {
        self.finish(if write.is_ok() {
            Outcome::Refused
        } else {
            Outcome::WriteFailed
        });
        write.map(|_| ())
    }

    pub(crate) fn written<E>(self, write: Result<bool, E>) -> Result<(), E> {
        match write {
            Ok(ok) => {
                self.reply(ok);
                Ok(())
            }
            Err(error) => {
                self.finish(Outcome::WriteFailed);
                Err(error)
            }
        }
    }

    pub(crate) fn reply(self, ok: bool) {
        self.finish(if ok { Outcome::Ok } else { Outcome::ErrorReply });
    }

    pub(crate) fn finish(mut self, outcome: Outcome) {
        self.record(outcome);
    }

    pub(crate) fn result<T, E>(self, result: Result<T, E>) -> Result<T, E> {
        self.finish(if result.is_ok() {
            Outcome::Ok
        } else {
            Outcome::Failed
        });
        result
    }

    pub(crate) fn sqlite<T>(self, result: rusqlite::Result<T>) -> rusqlite::Result<T> {
        self.finish(match &result {
            Ok(_) => Outcome::Ok,
            Err(error) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
                Outcome::Busy
            }
            Err(_) => Outcome::Failed,
        });
        result
    }

    fn record(&mut self, outcome: Outcome) {
        if let Some((recorder, start_us)) = self.started.take() {
            let event = Event {
                start_us,
                end_us: recorder.now_us(),
                outcome,
            };
            // Each targeted acquisition also contributes once to the Store-wide total.
            if matches!(
                self.stage,
                Stage::PauseNowReceiptLock
                    | Stage::PauseNowTransactionLock
                    | Stage::CancelReceiptLock
                    | Stage::CancelTransactionLock
            ) {
                recorder.series[Stage::StoreLock as usize].record(event);
            }
            recorder.series[self.stage as usize].record(event);
            recorder.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // Early returns and cancelled waits must never look like success.
        self.record(Outcome::Unknown);
    }
}

pub(crate) fn report(serve_ok: bool) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    if !recorder.active.swap(false, Ordering::SeqCst) {
        return;
    }
    let in_flight = recorder.in_flight.load(Ordering::SeqCst);
    #[derive(Serialize)]
    struct Summary<'a> {
        agentpane_baseline: u8,
        serve_ok: bool,
        elapsed_us: u64,
        in_flight: u64,
        series: Vec<&'a Series>,
    }
    let summary = Summary {
        agentpane_baseline: 1,
        serve_ok,
        elapsed_us: recorder.now_us(),
        in_flight,
        series: recorder
            .series
            .iter()
            .filter(|s| s.counts.iter().any(|(_, n)| n.load(Ordering::Relaxed) > 0))
            .collect(),
    };
    if let Ok(mut bytes) = serde_json::to_vec(&summary) {
        bytes.push(b'\n');
        let _ = std::io::stderr().lock().write_all(&bytes);
    }
}

#[cfg(test)]
#[test]
fn baseline_keeps_totals_failures_and_rare_stages_under_pressure() {
    let scan = Series::new(Stage::ChatInventory);
    let exit = Series::new(Stage::SessionExit);
    let event = |outcome, elapsed: u64| Event {
        start_us: 2,
        end_us: 2 + elapsed,
        outcome,
    };
    for _ in 0..DETAIL_LIMIT {
        scan.record(event(Outcome::Ok, 20_000));
    }
    scan.record(event(Outcome::Failed, 20_001));
    let held = scan.events.lock().unwrap();
    scan.record(event(Outcome::Failed, 20_001));
    exit.record(event(Outcome::Ok, 3));
    assert_eq!(held.len(), DETAIL_LIMIT);
    assert_eq!(
        scan.total_us.load(Ordering::Relaxed),
        DETAIL_LIMIT as u64 * 20_000 + 2 * 20_001
    );
    assert_eq!(scan.over_20000_us.load(Ordering::Relaxed), 2);
    assert_eq!(
        scan.counts[Outcome::Failed as usize]
            .1
            .load(Ordering::Relaxed),
        2
    );
    assert_eq!(scan.overflow.load(Ordering::Relaxed), 1);
    assert_eq!(scan.contended.load(Ordering::Relaxed), 1);
    assert_eq!(exit.events.lock().unwrap().len(), 1);
}
