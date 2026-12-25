# Deterministic Explorer Activation

These are default triggers. Explicit user direction can request additional
exploration or skip planning, rescue or final Explorer work. Record the
decision, unavailable roles and evidence limits. Preserve launch authority.

Explorer reduces total context only when it replaces broad manager discovery.
Do not activate it merely because the work feels unfamiliar.

## Bounded scope census

Before launch, read the repository router and its one routed task guide
when present. In global mode without them, use
[project discovery](maintenance.md#global-setup-and-discovery). Keep the
same limits of at most four targeted searches and six relevant source files. Identify the production modules, source sets/platforms, owner
symbols, expected production edit set, and focused verification commands.

Use explicit project trigger adaptations where documented. Otherwise, launch
one planning Explorer only when at least one condition holds:

1. Production edits span two or more build modules.
2. Production edits span two or more platform-specific source sets or backend
   implementations.
3. The requested behavior changes a public API, persistence/network/auth
   contract, dependency binding, platform bridge, backend ownership, or
   release/signing/distribution contract.
4. The request explicitly asks for repository-wide, entire-project,
   all-consumer, every-implementation, or whole-area audit coverage.
5. The expected non-mechanical production edit set exceeds eight files
   and the manager cannot document the affected consumers and their checks.
   A known mechanical change or a complete consumer/check map removes only
   this size trigger. Record the map and remaining uncertainty. Keep explicit
   requests, contract changes, broad coverage, rescue and all other triggers.
6. A structural ownership/refactoring change targets a production file over
   2,000 lines.
7. After the census, the manager still cannot name the production module,
   source set, owner symbol, edit boundary, and focused verification command.

A mechanical change applies one already-resolved transformation without
changing control flow, data flow, ownership, or behavior. Test-only modules do
not satisfy the multi-module trigger unless production behavior crosses them.
A shared/common source set alone is one source set. Preserving a sensitive
existing contract does not satisfy the contract-change trigger.

## Rescue activation

During implementation or review, allow one rescue Explorer only when:

1. the same verification gate still fails after two consecutive repair
   attempts;
2. a failure reveals an unplanned production module, source set, or platform
   implementation;
3. a production path outside the approved edit set appears and cannot be
   attributed safely;
4. two review roles cite conflicting current-source evidence for the same
   acceptance criterion; or
5. four additional targeted searches still cannot identify the owner of a
   newly discovered behavior.

One rescue is the default maximum. A second requires a concrete manager
justification and explicit user approval.

## Invocation and measurement

Give Explorer one bounded evidence question. Require only the fact the census
could not establish, which observation would settle it, which proposed work
would be withdrawn if the premise fails, current file/symbol evidence, and
remaining uncertainty. Apply the [absence-claim discipline](guidance-quality.md#completion-criteria-and-review-scope)
before reporting missing behavior. Do not request a restatement of the user request, plan,
full diff, logs, counts already in the ledger, or implementation narrative.
Target at most about 800 words; a no-material-delta response should stay under
about 150.

Record the exact trigger, elapsed time, prompt/result size or available token
counts, unique evidence, decision change, manager reads avoided, downstream
rereading, and accepted finding. Retain the role only while the triggering
uncertainty remains active.
