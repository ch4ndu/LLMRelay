# Review budgets and dispositions

## User decisions

Apply the [task policy](../assets/progression-policy.json) once per new task.
All TRIP recommendations are defaults. Explicit user direction can add, skip,
repeat or change exploration, planning, plan or code review, checks, final review,
repair, manager handoff or acceptance. This includes unavailable roles,
structural objections and closed decisions. Never infer a waiver from a
grant, a report, silence or a failed call.

Ask one short question about the decision at hand. Name the revision,
recommended action, evidence, remaining risk, affected call budget and cost.
Link details in the report. Offer relevant alternatives, including inspection,
extension, repair, waiver, acceptance with exceptions, replan, pause or cancel.
Keep every unaffected step. Bind a plan waiver to the exact inspectable revision. It alone grants no edits. Require
explicit scope and edit authority even when planning is skipped. One clear
instruction may waive review, approve the named scope and authorize edits
together. Record each part without asking again.

Honor a clear combined instruction once. “Fix this finding” covers that
correction, affected checks, one retained review and the necessary fresh
verifier within existing permissions. Record any corresponding extra calls
once. It grants no unrelated edits, further repairs or change to a task cap.
A capacity grant alone never orders dispatch or repair. Resolve ambiguity,
changed inputs or new authority before affected work. Keep project limits,
ownership, sandbox, execution, disclosure, credentials, device, Git and
release permissions intact.

## One lineage and three counts

Bind each gate to the task's stable report, canonical scope, logical role and
lane. Normalize scope and path aliases to the same owned outcome before looking
up prior attempts. Resume, generations, spelling changes, candidate revisions
and expressly authorized profile changes carry the same lineage and counters.
Use distinct invocation IDs and artifact paths. Reconcile a receipt and its
result at most once under that identity, including after a resume.

Record delivery, substantive assessment and gate closure separately:

- A verified host dispatch or a successful provider spawn is a delivery.
  Missing observations, unresolved identity, a killed launcher, incomplete or
  failed persistence, and potentially live provider work leave recovery ambiguous.
  Charge an ambiguous attempt to the applicable allowance and task cap and stop replacement.
  Never infer pre-dispatch failure from silence, a launcher exit, or elapsed time.
- A positive pre-dispatch rejection after validated output paths, with a matching
  runner receipt and intact persistence, establishes that the provider never
  started. It consumes no delivery. A missing marker or legacy receipt
  leaves the delivery observation unknown. Apply this rule to every review.
- Count a substantive assessment when the response contains usable engineering
  judgment about the actual candidate, including findings returned with a failed
  runner status. Inspect the original result, provenance and scope. An exit code,
  nonempty file, token-looking verdict or an exit-zero report that could not read
  the source is insufficient. Keep useful findings from a delivery failure and
  charge the substantive round; a failed delivery cannot close the gate.
- Record independent approval only on a valid explicit approving judgment from the configured independent role
  for the candidate and verified required evidence. For a failed gate, preserve
  the assessment, manager disposition, evidence and unresolved requirement.

For risky transitions, identify the property at stake, failing sequence,
nearest adjacent case and cheapest check that distinguishes them. If two
repairs fail on the same property, revisit the design and ownership before
another attempt. Stay within authority and preserve the counts. Reviewers
identify explicit exceptions and documented [compile pilot](engineering-baseline.md#optional-compile-pilot) deferrals without reporting a pass for omitted checks.

## Ordinary plan and code review

Grant five plan deliveries and five ordinary code deliveries at task start.
Stop each on approval. Use focused retained rechecks after consolidated
in-scope revisions and affected checks, without round-by-round prompts.
Start code review on the integrated candidate. Keep one task-wide
`code_round` for ordinary deliveries. Exhaustion pauses automatic work and
opens a user decision. Never borrow conditional final allowances.

Allow any positive whole number of extra rounds without a workflow ceiling,
or continue until approval under a positive user-selected task review cap.
The cap counts all delivered and ambiguous reviews across the lineage,
including replacements, fresh finals and dedicated rechecks. It measures
neither dollars nor writer calls. Only explicit user direction can change
the cap. Record revocation of unused extensions without refunding spend.

Before dispatch reserve against both the applicable allowance and the cap
in one serialized report update, accounting for pending reservations.
For review until approval, the remaining task cap bounds the selected
extension. Stop earlier on approval, a hold or a new authority requirement.
Charge once per invocation. Release only proven nondelivery. Keep ambiguous calls
charged and reconcile possible effects before replacement. A failed,
missing or malformed result never authorizes a silent retry. Explain the
cause and changed conditions and obtain explicit retry direction within
remaining limits. Replan, rework, restart and profile changes inherit only
unspent capacity. Preserve zero balances and historical terms until explicit
adoption at a safe boundary. For [session role overrides](../SKILL.md#session-role-overrides),
check the selected profile before dispatch. Reuse matching proof and
requalify only when evidence is missing or stale.

## Verdicts and final disposition

Use the same prompt contract in plan, code, and final reviews, including focused
rechecks. Require exactly one terminal verdict from
`APPROVED`, `REQUEST_CHANGES`, or `NEEDS_REWORK`, with findings and evidence.
Check the prompt before launch and validate the returned judgment against the
reviewed candidate. Specify candidate identity, scope, evidence and exclusions.
The final verifier is fresh, exact-profile, read-only and limited to verification.

Use one initial fresh final review. Approval proceeds to manager conformance.
A structural objection calls for a planning decision. A missing judgment,
unavailable role or unresolved delivery opens a decision. Reconcile any
uncertain effects before dispatch, inspection or acceptance. Offer waiting,
an explicitly selected qualified profile, or proceeding with an exception.
Never silently substitute a role or relax a launch requirement.

For a scoped `REQUEST_CHANGES`, one automatic cycle is available even after
five ordinary code calls. Check remaining capacity for the entire path first.

- For an evidence dispute, keep the candidate and contract frozen. Give a
  fresh verifier the original judgment, decisive corrected evidence and
  still-current checks. This uses the conditional follow-up.
- For a defect, consolidate one configured writer repair, rerun invalidated
  checks and obtain one dedicated retained code recheck. Count it in
  `final_recheck_round`, separately from `code_round`. Record the repair in
  `final_repair_round`. After explicit recheck approval refresh conformance
  and give a fresh verifier the candidate, findings, fixes and evidence.

Nonapproval or failed delivery pauses automatic progression. The user may
reopen a recheck, request more cycles or override the disposition. Archive
each approved or closed cycle before the next, preserving unique request,
reviewer, session, candidate, original verdict, evidence and charges even for
identical bytes. Never reclassify a dedicated recheck.

## Acceptance

Only the user can directly accept with exceptions, including bypassing
manager handoff. Verify writer quiescence, ownership, settled effects and
the latest complete inspectable saved candidate against its base, paths,
modes, deletions and hashes. Bind the decision to those exact bytes and
consumed requests. Refresh changed main work before acceptance. For isolated
drift disclose differences and require explicit saved-only confirmation.
Never overwrite later edits or treat a waiver as proof of integrity.
If no trustworthy version exists, offer inspection, cancellation or new
planning with disclosed missing carryover. A changed policy identity requires
a linked successor for further paid work. Keep the original record intact.

Use “Accepted” for normal acceptance, “Accepted with exceptions” for
disclosed departures, or “Accepted without independent verification” when
independent verification is absent. Keep original negative, unavailable and
missing results visible. Never infer a pass, approved lesson, qualification,
integration or release from acceptance. Exceptions satisfy acceptance only.
Keep the label visible to dependents. Preserve ordinary handoff requirements
and downstream identity and integration checks.
