# Rust host engineering

For a mutation that can outlive its caller, explain **what may already have
happened, who finishes the work and what evidence makes a retry safe**.
Use the code, tests or review description. Routine changes need no extra
paperwork. Apply the [coding standards](CODING_STANDARDS.md) and
[engineering gate](ENGINEERING_WORKFLOW.md) to the affected paths.

## Keep ownership visible

- Transport owns framing, limits, peer validation and reply mapping. Give one
  operation owner responsibility for admission, domain decisions, persistence
  and effects. Share policy across clients with the same contract. Recheck
  mutable authority at the handoff that depends on it.
- Group code by feature and the state transition it owns. Name the use case in
  a function or method there. Extract pure decisions where practical. Keep
  cohesive helpers in a private child module beside their callers. Inherent
  methods in that module can keep existing method paths without a wrapper.
  Widen visibility deliberately and avoid mechanical splits.
- A private module can still reach parent state, so privacy alone does not
  establish ownership. Review dependency direction, shared data and intentional
  coupling. Avoid cycles and layers that own no decision. Treat about 1,000 lines
  of handwritten implementation, counted apart from tests, as a signal to review
  cohesion.
- Prefer one cohesive extraction at a time, separate from behavior changes.
  Preserve guard order, commit points and uncertain outcomes. Reuse existing
  reservations and receipts when they suffice. Keep one package unless a second
  consumer, an enforceable boundary or a measured build benefit justifies a crate.
- Assemble long-lived services when constructing `Application`. Pass helpers
  borrowed values or a specific capability. Move or clone only when the receiver
  needs independent ownership. Cloning an `Arc` shares the underlying state.
- Use a closure for one varying action, as in `enqueue_with`, and a narrow
  trait for related capabilities that vary, as in Policy and Worker. Prefer
  static dispatch where practical. A borrowed trait object supports runtime
  variation. Pass the transaction's connection to checks that need its view.

## Model decisions in types

- Use typed commands and exhaustive matches for closed business states. Give
  identifiers distinct validated types when confusion could target the wrong
  resource. Enforce local invariants in constructors. Revalidate live identity,
  version and authority when acting.
- Separate transport, stored and domain types where their rules differ.
  Preserve field names, missing versus null versus empty values, version
  negotiation and existing strictness. Refuse unsupported actions safely.
  Never treat unknown state as success or replace an incompatible database
  with a new one.
- Return typed outcomes or causes when callers take different recovery paths.
  Add safe context with `anyhow` at the application boundary and preserve the
  cause. Keep join failure distinct from the worker result. Do not parse
  display text for decisions or introduce production panic paths.

## Bound work through cancellation

- Identify where synchronous work runs. Keep SQLite calls, blocking filesystem
  sequences, PTY operations and process waits off async executor threads.
  Reuse existing admission. Native dispatch already holds capacity, so do
  not acquire it twice.
- Bound each worker's capacity and name the owner responsible for completion
  or draining. Move permits into the work they cover. A started
  `spawn_blocking` closure can outlive its waiter and must keep its permit
  until completion. Trace cancellation before admission, during work and at
  shutdown, including phone request dispatch and shutdown draining.
- At `select!`, timeouts and dropped futures, identify what progress survives.
  Keep partial frame progress with the stream or close it. A cancelled write
  may already have delivered bytes.
- Keep synchronous locks and transactions out of suspension points. Identify
  any that span an await and explain the required ordering. Preserve checks
  through the immediate launch handoff. Release database and authorization
  guards before remote waits or waiting for a child to finish.

## Identify commit points and recover safely

- Bind SQL values and allowlist dynamic SQL structure. Reuse the store and its
  connection settings. Choose transaction mode for contention and intent.
  A consistent read can be deferred. A read that determines a write may need
  immediate writer admission. Check expected row counts on conditional updates.
  Preserve each operation's response when zero rows change. If refusal, replay
  and a lost race are all possible, check which occurred in the same transaction.
- Let the operation owner commit. Extracted helpers may borrow its connection
  or transaction but must not hide a commit. Keep invariants that span features
  or tables with the whole operation, including rollback, late generations,
  version checks, restore and recovery. Tables need not map one-to-one to owners.
- For database-only changes, commit related state, audit and receipt together
  where required. Handle commit errors explicitly. After interruption or
  uncertain commit, check durable state and receipts to establish what persisted.
  Keep an unresolved outcome uncertain. Retry only a proven safe, bounded unit
  within its deadline and reread mutable preconditions.
- For recoverable external effects, persist required intent before handoff.
  Bind it to the operation's scope and exact input. Revalidate immediately
  before acting and record the outcome against that intent. Distinguish pending,
  proven refusal, applied and uncertain outcomes under the feature contract.
  Reconcile unknown outcomes before retry. A busy error or lost reply alone
  never authorizes repeating an external action. Keep exact replay separate
  from a repair that needs its own authorization.
- Files, SQLite and remote services have separate commit points. Preserve
  lock, write, sync, rename and transaction ordering. Delivery save syncs the
  journal under lock before committing SQLite. Startup reconciliation must
  handle a file ahead of SQLite. Parent directory sync can fail after publication.

## Contain process and diagnostic risks

- Track process ownership, generation, shutdown, reaping and surviving process
  groups. Establish process quiescence and delivery independently. A dropped
  handle, elapsed deadline or stop signal proves neither. Preserve uncertainty
  when inspection fails.
- Prefer safe wrappers. Keep new or changed unsafe blocks small. Justify the
  actual ABI, lifetime, bounds or ownership assumptions nearby. Check operating
  system failures separately.
- Use structured diagnostics with bounded, approved fields. Review automatic
  argument capture and explicit fields. Exclude credentials, raw messages,
  transcripts and unreviewed error chains from logs and replies.

## Verify the failure boundary

Start with the smallest focused regression and reuse existing fixtures.
Use real temporary SQLite files for locking, persistence or reopening.
Control timing with channels, barriers or hooks. For real processes, bound
the wait for an observable condition. Keep live providers out of app tests.
When moving tests, keep their names and module paths or update the selectors.
Compare the active and ignored tests actually selected before and after.

| Changed path | Evidence to check |
| --- | --- |
| Admission | Cancellation before admission runs no work. After start, the worker holds capacity until completion. |
| Delivery | Inspect durable intent and required locks at handoff. Exercise revocation and lost replies without duplicating effects. |
| Storage or protocol | Exercise affected existing and new records. Reopen or reconnect and check that unsupported operations leave state safe. |
| Provider or workflow | Trace supported and refused paths through launch, interruption, recovery and user-visible readback. Distinguish fixtures, real-provider observations and human checks. |

Coordinate cross-cutting checks with the build owner using
`./scripts/verify.sh --quick`. Confirm the selected tests cover the changed
path. Reserve full verification for the [documented cases](../AGENTS.md#required-gates).
Report compilation, behavior, runtime observations and acceptance separately.
