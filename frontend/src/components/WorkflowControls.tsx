import { ErrorNotice } from "./ErrorNotice";
import { useEffect, useRef, useState } from "react";
import {
  ApiError,
  assertMutationEpoch,
  captureMutationEpoch,
  isInstanceSwitchRefusal,
  command,
  operation,
  operationId as newOperationId,
  operationIntent,
  reuseOperationIdentity,
  submitWorkflowCommand,
} from "../api";
import { TechnicalDetails } from "./ErrorNotice";
import {
  type ContinuationAction,
  type ContinuationActionKind,
  type DecisionExplanation,
  type DecisionOwner,
  type Project,
  type ProjectExecution,
  type Role,
  roleLabel,
  ROLES,
  type Session,
  type SwitchIntent,
  type Task,
  type WorkflowCommand,
  type WorkflowCommandResult,
  type WorkflowControl,
  workflowLabel,
  type WorkspaceMode,
} from "../types";
import { withStorageLock } from "../storageCoordination";

type WorkflowSubmitOptions = { keepUnresolved?: boolean; mutationEpoch?: number };
type StoredIdentity = { body: string; id: string };
// Native storage events reach other windows. This also updates controls in this window.
const workflowJournalChanged = "llmrelay:workflow-journal-changed";

const storedIdentity = (value: unknown): StoredIdentity | undefined => {
  if (
    typeof value !== "object" || value === null || Array.isArray(value) ||
    Object.keys(value).sort().join() !== "body,id"
  ) return undefined;
  const body: unknown = Reflect.get(value, "body");
  const id: unknown = Reflect.get(value, "id");
  if (typeof body !== "string" || typeof id !== "string" || !id.trim()) {
    return undefined;
  }
  try {
    const command: unknown = JSON.parse(body);
    if (
      typeof command !== "object" || command === null || Array.isArray(command)
    ) {
      return undefined;
    }
    const kind: unknown = Reflect.get(command, "kind");
    return typeof kind === "string" && !!kind.trim() &&
        typeof Reflect.get(command, "operation_id") === "string"
      ? { body, id }
      : undefined;
  } catch {
    return undefined;
  }
};

const readIdentities = (
  storageKey: string,
  required = false,
): Map<string, StoredIdentity> => {
  try {
    const raw = localStorage.getItem(storageKey);
    if (raw === null) return new Map();
    const value: unknown = JSON.parse(raw);
    if (!Array.isArray(value)) throw new Error("Saved requests are invalid.");
    const identities = new Map<string, StoredIdentity>();
    for (const entry of value) {
      if (!Array.isArray(entry) || entry.length !== 2) {
        throw new Error("A saved request is invalid.");
      }
      const name: unknown = entry[0];
      const identity = storedIdentity(entry[1]);
      if (
        typeof name !== "string" || !name || !identity || identities.has(name)
      ) {
        throw new Error("A saved request is invalid.");
      }
      identities.set(name, identity);
    }
    return identities;
  } catch (cause) {
    if (required) throw cause;
    return new Map();
  }
};

export interface WorkflowCommandRunner {
  /**
   * Submits `build(id)` once at a time. An identical earlier request whose
   * outcome is unknown keeps its operation ID, so the service applies it at
   * most once. A changed request (for example after the task version moved)
   * is held once for review instead; only the next explicit click sends it as
   * a new request, which the service then checks against current state.
   * With `keepUnresolved`, a changed request is never sent while an earlier
   * one is unresolved: commands without a version fence, such as creating a
   * profile, would otherwise apply both. Any failed resend of that earlier
   * request leaves it unresolved.
   */
  submit: (
    key: string,
    build: (operationId: string) => WorkflowCommand,
    options?: WorkflowSubmitOptions,
  ) => Promise<WorkflowCommandResult | undefined>;
  /** The stored request whose outcome is still unknown, if any. */
  unresolved: (key: string) => { body: string } | undefined;
  busy: boolean;
  error: string;
  /** Keys whose last request may or may not have been applied. */
  uncertain: ReadonlySet<string>;
  /** Uncertain keys whose next click sends a changed, new request. */
  reviewed: ReadonlySet<string>;
}

type JournalPublication =
  | { kind: "uncoordinated" | "unreadable" | "unsaved" | "held" }
  | { kind: "review"; prior: StoredIdentity }
  | { kind: "send"; identity: StoredIdentity; replayingUnresolved: boolean };

/**
 * Typed multi-workflow commands with persisted, replay-safe identities.
 * Several panels and windows of one task can share its key, so each change
 * re-reads storage under that key's storage lock.
 */
export function useWorkflowCommands(
  storageKey: string,
  onChanged: () => void,
): WorkflowCommandRunner {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [uncertain, setUncertain] = useState<ReadonlySet<string>>(
    () => new Set(readIdentities(storageKey).keys()),
  );
  const [reviewed, setReviewed] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  // Review consent covers only the earlier request that was shown, so another
  // window replacing it needs a fresh review.
  const reviewedIdentities = useRef(new Map<string, StoredIdentity>());
  const uncertainError = useRef<{ key: string; identity: StoredIdentity } | undefined>(undefined);
  const inFlight = useRef(false);
  // Aborted when the panel closes or its storage key changes: a queued
  // request is then neither published nor sent, and a request already sent
  // settles its journal entry without UI callbacks.
  const lifecycle = useRef(new AbortController());
  useEffect(() => {
    const current = new AbortController();
    lifecycle.current = current;
    inFlight.current = false;
    setBusy(false);
    setError("");
    uncertainError.current = undefined;
    reviewedIdentities.current.clear();
    setReviewed(new Set());
    setUncertain(new Set(readIdentities(storageKey).keys()));
    const onLocalWrite = (event: Event) => {
      if (event instanceof window.CustomEvent && event.detail === storageKey) syncJournalStatus();
    };
    const onStorage = (event: StorageEvent) => {
      if (event.key === storageKey || event.key === null) syncJournalStatus();
    };
    window.addEventListener(workflowJournalChanged, onLocalWrite);
    window.addEventListener("storage", onStorage);
    return () => {
      current.abort();
      window.removeEventListener(workflowJournalChanged, onLocalWrite);
      window.removeEventListener("storage", onStorage);
    };
  }, [storageKey]);
  const syncJournalStatus = () => {
    let identities: Map<string, StoredIdentity>;
    try {
      identities = readIdentities(storageKey, true);
    } catch {
      return;
    }
    for (const [key, prior] of reviewedIdentities.current) {
      const saved = identities.get(key);
      if (saved?.id !== prior.id || saved.body !== prior.body) reviewedIdentities.current.delete(key);
    }
    const failed = uncertainError.current;
    if (failed) {
      const saved = identities.get(failed.key);
      if (saved?.id !== failed.identity.id || saved.body !== failed.identity.body) {
        uncertainError.current = undefined;
        setError("");
      }
    }
    setReviewed(new Set(reviewedIdentities.current.keys()));
    setUncertain(new Set(identities.keys()));
  };
  const notifyJournalChange = () => window.dispatchEvent(
    new window.CustomEvent(workflowJournalChanged, { detail: storageKey }),
  );
  const markReviewed = (key: string, prior: StoredIdentity | undefined) => {
    if (prior) reviewedIdentities.current.set(key, prior);
    else reviewedIdentities.current.delete(key);
    setReviewed((current) => {
      const next = new Set(current);
      if (prior) next.add(key);
      else next.delete(key);
      return next;
    });
  };
  const publish = (
    key: string,
    body: string,
    keepUnresolved: boolean,
  ): JournalPublication => {
    let identities: Map<string, StoredIdentity>;
    try {
      identities = readIdentities(storageKey, true);
    } catch {
      return { kind: "unreadable" };
    }
    const prior = identities.get(key);
    if (prior && prior.body !== body) {
      if (keepUnresolved) return { kind: "held" };
      const consent = reviewedIdentities.current.get(key);
      if (consent?.id !== prior.id || consent.body !== prior.body) {
        return { kind: "review", prior };
      }
    }
    const identity = { body, id: prior?.body === body ? prior.id : newOperationId() };
    try {
      identities.set(key, identity);
      localStorage.setItem(storageKey, JSON.stringify([...identities]));
    } catch {
      return { kind: "unsaved" };
    }
    // A refused replay (for example an expired sign-in rejected before the
    // service looks the operation up) says nothing about the stored original,
    // so only its own success settles it.
    return { kind: "send", identity, replayingUnresolved: keepUnresolved && prior?.body === body };
  };
  const forget = (key: string, identity: StoredIdentity) => {
    const identities = readIdentities(storageKey, true);
    const current = identities.get(key);
    if (current?.id !== identity.id || current.body !== identity.body) return;
    identities.delete(key);
    localStorage.setItem(storageKey, JSON.stringify([...identities]));
  };
  const settle = (key: string, identity: StoredIdentity) =>
    withStorageLock(storageKey, () => forget(key, identity)).catch(() => {
      // Keeping a settled operation ID is safe to replay.
    });
  const publishAndSend = async (
    key: string,
    build: (operationId: string) => WorkflowCommand,
    keepUnresolved: boolean,
    signal: AbortSignal,
    mutationEpoch: number,
  ) => {
    const body = JSON.stringify(build(""));
    const publication = await withStorageLock(
      storageKey,
      () => {
        assertMutationEpoch(mutationEpoch);
        return publish(key, body, keepUnresolved);
      },
      signal,
    ).catch((cause): JournalPublication => {
      if (isInstanceSwitchRefusal(cause)) throw cause;
      return { kind: "uncoordinated" };
    });
    if (publication?.kind === "send") notifyJournalChange();
    // An identity published just before the panel closed stays retained;
    // replaying it later is safe because it was never sent.
    if (!publication || signal.aborted) return undefined;
    switch (publication.kind) {
      case "uncoordinated":
        setError("This browser could not coordinate browser storage with your other open LLMRelay windows, so this request was not saved and nothing new was sent. Keep this page open and try again.");
        return undefined;
      case "unreadable":
        setError("Saved requests could not be read safely. They have been kept unchanged. Restore browser storage or the saved requests and refresh before trying again; nothing new was sent.");
        return undefined;
      case "unsaved":
        setError("This request could not be saved for recovery. Restore browser storage and try again; nothing new was sent.");
        return undefined;
      case "held":
        syncJournalStatus();
        return undefined;
      case "review":
        syncJournalStatus();
        markReviewed(key, publication.prior);
        return undefined;
      case "send":
        break;
    }
    const { identity, replayingUnresolved } = publication;
    markReviewed(key, undefined);
    try {
      const result = await submitWorkflowCommand(build(identity.id), mutationEpoch);
      await settle(key, identity);
      notifyJournalChange();
      if (signal.aborted) return undefined;
      onChanged();
      return result;
    } catch (cause) {
      const unknown = replayingUnresolved ||
        (cause instanceof ApiError && cause.ambiguous);
      if (!unknown) await settle(key, identity);
      if (!signal.aborted) {
        if (unknown) uncertainError.current = { key, identity };
        setError(cause instanceof Error ? cause.message : String(cause));
      }
      notifyJournalChange();
      if (!signal.aborted) onChanged();
      return undefined;
    }
  };
  const submit = async (
    key: string,
    build: (operationId: string) => WorkflowCommand,
    options: WorkflowSubmitOptions = {},
  ) => {
    if (inFlight.current) return undefined;
    const signal = lifecycle.current.signal;
    inFlight.current = true;
    setBusy(true);
    uncertainError.current = undefined;
    setError("");
    try {
      const mutationEpoch = options.mutationEpoch ?? captureMutationEpoch();
      return await publishAndSend(
        key,
        build,
        options.keepUnresolved === true,
        signal,
        mutationEpoch,
      );
    } catch (cause) {
      if (!isInstanceSwitchRefusal(cause)) throw cause;
      if (!signal.aborted && cause instanceof Error) setError(cause.message);
      return undefined;
    } finally {
      if (!signal.aborted) {
        inFlight.current = false;
        setBusy(false);
      }
    }
  };
  const unresolved = (key: string) => readIdentities(storageKey).get(key);
  return { submit, unresolved, busy, error, uncertain, reviewed };
}

export function UncertainRequestNotice(
  { changed = false }: { changed?: boolean },
) {
  return (
    <p className="warning" role="status">
      {changed
        ? "An earlier request for this action may already have been applied, and the page has changed since. Review the current state shown here. Choosing the action again sends a new request for what is shown now; LLMRelay refuses it if it no longer applies."
        : "An earlier request for this action may already have been applied. Refresh and check the current state first. Trying again without other changes sends the same request, which LLMRelay applies at most once."}
    </p>
  );
}

/**
 * Whether a TRIP role's effective session and generation agree on a settled
 * state. An exited session whose generation is still stopping is not settled:
 * replacing or probing the role then would race the old generation's stop.
 */
export function generationSettled(session: Session | undefined): boolean {
  // An older snapshot without these fields is never treated as settled.
  if (
    !session?.generation_status || session.has_newer_generation === undefined
  ) {
    return false;
  }
  if (
    session.has_newer_generation === true || session.has_newer_generation === 1
  ) {
    return false;
  }
  const quiescent = session.process_group_quiescent === true ||
    session.process_group_quiescent === 1;
  return (session.status === "running" &&
    session.generation_status === "running") ||
    (session.status === "exited" && session.generation_status === "exited" &&
      quiescent);
}

/** The backend's family resolver treats a task without a selection as TRIP. */
export const isSingleAgentTask = (task: Task) =>
  task.workflow?.family === "single_agent";

/** Who is expected to act, in plain words. */
export const ownerLabel = (owner: DecisionOwner | string) =>
  owner === "human"
    ? "You"
    : owner === "service"
    ? "LLMRelay"
    : owner === "provider"
    ? "The agent"
    : "Outside LLMRelay";

/** Blocker codes meaning the project's workflow setup must be finished or
 * reviewed first. Their backend message is a diagnostic, so it belongs under
 * Technical details rather than as the explanation. */
const PROJECT_SETUP_BLOCKERS = new Set([
  "task.project_ready",
  "scheduler.project_readiness_stale",
  "workflow.project_readiness_stale",
]);

/** A plain explanation when `code` is a project-setup blocker, otherwise
 * undefined so the caller keeps its own message. */
export const projectSetupProblem = (
  project: Project | undefined,
  code: string | undefined,
) => {
  if (!code || !PROJECT_SETUP_BLOCKERS.has(code)) return undefined;
  switch (project?.trip?.readiness ?? "not_initialized") {
    case "not_initialized":
      return "This project has not been set up yet, so this task cannot start. Open project setup to set it up; the task is kept.";
    case "setup_in_progress":
      return "Project setup has not been finished yet, so this task cannot start. Open project setup to finish it; the task is kept.";
    case "needs_upgrade_review":
      return "The project's workflow setup changed and needs your review before this task can start. Open project setup to review it; the task is kept.";
    default:
      return "The project's workflow setup needs attention before this task can start. Open project setup to see what to fix; the task is kept.";
  }
};

const actionTitles: Record<ContinuationActionKind, string> = {
  exact_resume: "Session stopped before finishing",
  fresh_accounted_retry: "Needs a fresh session",
  replace_stale_authority: "Needs updated agent settings",
  wait_for_exit: "Waiting for the agent to stop",
  wait_for_capacity: "Waiting for a free agent slot",
  wait_for_service: "Waiting for LLMRelay to be ready",
  recover_ownership: "Confirm the agent has stopped",
  retry_graceful_stop: "Agent did not stop in time",
  force_stop_exact_process: "Force stop is available",
  prepare_corrected_runtime: "Profile needs a new verification",
  authorize_implementation: "Approved plan is waiting to start",
  migrate_attempt: "Move to the current workflow",
  authorize_additional_explorer: "Extra Explorer call needs your approval",
  recover_setup_apply: "Setup installation needs recovery",
  recover_workspace_reservation: "Workspace could not be prepared",
  continue_fresh_dispatch: "Can continue with a new session",
  start_managed_legacy_attempt: "Imported task needs a fresh start",
  refresh_and_reconcile: "A request was rejected",
  authorization_required: "Needs a new approval",
  recover_failed_step: "An automatic step failed",
  terminal_incomplete: "Cannot continue automatically",
};

export function WorkflowControls(
  {
    task,
    project,
    execution,
    controls = [],
    sessions = [],
    switches = [],
    actions = [],
    decision,
    onChanged,
    onOpenSetup = () => {},
    onOpenRecoveryRecord,
  }: {
    task: Task;
    project?: Project;
    execution?: ProjectExecution;
    controls?: WorkflowControl[];
    sessions?: Session[];
    switches?: SwitchIntent[];
    actions?: ContinuationAction[];
    decision?: DecisionExplanation;
    onChanged: () => void;
    onOpenSetup?: (projectId: string) => void;
    /** Opens the exact recovery record, or returns why it cannot. */
    onOpenRecoveryRecord?: (
      attemptId: string,
      recoveryId: string,
    ) => string | undefined;
  },
) {
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [routeNotice, setRouteNotice] = useState("");
  const [requestNotice, setRequestNotice] = useState("");
  const mutationInFlight = useRef(false);
  const checkoutCommands = useWorkflowCommands(
    `llmrelay.checkout.operations.${task.id}`, onChanged,
  );
  const [workspaceChoice, setWorkspaceChoice] = useState<
    { version: number; mode: WorkspaceMode } | undefined
  >();
  const workspaceMode = task.workflow?.workspace_mode ?? "isolated_worktree";
  const selectedWorkspace = workspaceChoice?.version === task.version
    ? workspaceChoice.mode : workspaceMode;
  const [consentedScope, setConsentedScope] = useState("");
  const checkoutScope = task.workflow?.checkout_scope;
  const scopeCurrent = checkoutScope?.task_id === task.id &&
    checkoutScope.project_id === task.project_id &&
    checkoutScope.workspace_mode === "main_checkout";
  const consentBinding = scopeCurrent ? `${task.version}:${checkoutScope.scope_hash}` : "";
  const consented = !!consentBinding && consentedScope === consentBinding;
  const [verificationRole, setVerificationRole] = useState<Role>("implementer");
  const [verificationNotice, setVerificationNotice] = useState("");
  const setupProblem = isSingleAgentTask(task)
    ? undefined
    : projectSetupProblem(
      project,
      decision?.primary_blocker?.code,
    );
  const operationStorageKey = `llmrelay.workflow.operations.${task.id}`;
  const commandIdentities = useRef(
    new Map<string, { body: string; id: string }>(
      (() => {
        try {
          const value = JSON.parse(
            localStorage.getItem(operationStorageKey) || "[]",
          );
          return Array.isArray(value) ? value : [];
        } catch {
          return [];
        }
      })(),
    ),
  );
  const persistOperationIdentities = () =>
    localStorage.setItem(
      operationStorageKey,
      JSON.stringify([...commandIdentities.current]),
    );
  const send = async (kind: string, body: Record<string, unknown> = {}) => {
    if (mutationInFlight.current) return;
    const intent = {
      kind,
      task_id: task.id,
      ...body,
    };
    const key = `command:${operationIntent(intent)}`;
    const stable = reuseOperationIdentity(commandIdentities.current.get(key), {
      ...intent,
      expected_version: task.version,
    });
    const { id, request } = stable;
    commandIdentities.current.set(key, { body: JSON.stringify(request), id });
    persistOperationIdentities();
    mutationInFlight.current = true;
    setBusy(key);
    setError("");
    setRequestNotice("");
    try {
      await command({
        ...request,
        operation_id: id,
      } as never);
      setRequestNotice(kind === "control"
        ? `${String(body.action).replaceAll("_", " ")} requested. The service has recorded the request; refresh to check whether it is queued, blocked or applied. This receipt does not prove the agent resumed.`
        : "Request recorded. Refresh to check the service's current state.");
      commandIdentities.current.delete(key);
      persistOperationIdentities();
      onChanged();
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.ambiguous)) {
        commandIdentities.current.delete(key);
        persistOperationIdentities();
      }
      setError(
        cause instanceof ApiError && cause.ambiguous
          ? `${cause.message} The operation ID is retained; refresh and reconcile before retrying.`
          : cause instanceof Error
          ? cause.message
          : String(cause),
      );
      onChanged();
    } finally {
      mutationInFlight.current = false;
      setBusy("");
    }
  };
  const control = (action: string, payload: Record<string, unknown> = {}) =>
    send("control", { action, payload });
  const sendBrowserOperation = async (
    kind: string,
    body: Record<string, unknown>,
  ) => {
    if (mutationInFlight.current) return;
    const request = { kind, ...body };
    const key = `operation:${operationIntent(request)}`;
    const stable = reuseOperationIdentity(
      commandIdentities.current.get(key),
      request,
    );
    const { id, request: stableRequest } = stable;
    commandIdentities.current.set(key, {
      body: JSON.stringify(stableRequest),
      id,
    });
    persistOperationIdentities();
    mutationInFlight.current = true;
    setBusy(key);
    setError("");
    setRequestNotice("");
    try {
      const result = await operation({ ...stableRequest, operation_id: id } as never);
      const outcomes: unknown[] = Array.isArray(result.outcomes) ? result.outcomes : [];
      const resumeBlocked = result.state === "blocked" || result.state === "held" || outcomes.some((outcome) =>
        outcome !== null && typeof outcome === "object" && "state" in outcome &&
        (outcome.state === "blocked" || outcome.state === "held"));
      const isResume = ["role_resume", "runtime_probe_resume", "restart_resume"].includes(kind);
      const resumedRoleProcess = kind === "role_resume" && result.status === "running_resumed";
      const resumedVerificationProcess = kind === "runtime_probe_resume" && result.status === "running_resumed_unverified";
      const resumedRestartProcess = kind === "restart_resume" && result.state === "resumed";
      setRequestNotice(!isResume
        ? "Request recorded. Refresh to check the service's current state."
        : result.state === "queued" || result.state === "admitting"
        ? "Resume is queued or awaiting admission; it has not been confirmed running. Refresh to follow its state."
        : resumeBlocked
        ? "Resume is blocked. Check the current recovery actions before choosing another step."
        : resumedVerificationProcess
        ? "The verification process resumed, and verification remains pending. This receipt does not confirm acceptance of its new turn or completed verification. Refresh to follow acceptance and verification."
        : resumedRoleProcess || resumedRestartProcess
        ? "The service confirmed the resumed process. This receipt does not confirm acceptance of its new turn or completion of its work. Refresh to follow current activity."
        : "Request recorded. Running or resumed state is not yet confirmed; refresh to check it.");
      commandIdentities.current.delete(key);
      persistOperationIdentities();
      onChanged();
    } catch (cause) {
      if (!(cause instanceof ApiError && cause.ambiguous)) {
        commandIdentities.current.delete(key);
        persistOperationIdentities();
      }
      setError(
        cause instanceof ApiError && cause.ambiguous
          ? `${cause.message} The operation ID is retained; refresh and reconcile before retrying.`
          : cause instanceof Error
          ? cause.message
          : String(cause),
      );
      onChanged();
    } finally {
      mutationInFlight.current = false;
      setBusy("");
    }
  };
  const terminal = task.archived ||
    ["done", "cancelled"].includes(task.lifecycle);
  const attemptId = task.active_attempt?.id;
  const providerHeld = sessions.some((session) => session.provider_failure_holds?.some((hold) =>
    hold.task_id === task.id && hold.attempt_id === attemptId));
  const failureStopPending = sessions.some((session) => session.task_id === task.id && session.attempt_id === attemptId &&
    session.failure_stop_pause && session.failure_stop_pause.state !== "finished");
  const failureEligibilityUnknown = !decision && sessions.some((session) =>
    session.task_id === task.id && session.attempt_id === attemptId && !!session.failure_stop_pause);
  const managerControl = controls.find((value) =>
    value.attempt_id === attemptId &&
    ["manager_stop", "manager_change"].includes(value.kind) &&
    !["finished", "cancelled", "superseded", "rejected"].includes(value.state)
  );
  const managerRevisions = task.role_settings.filter((value) =>
    value.role === "manager"
  ).sort((left, right) => right.revision - left.revision);
  const requestedManager = managerRevisions[0];
  const effectiveManager = managerRevisions.find((value) =>
    value.effective_generation_id
  );
  const managerSession = sessions.find((value) =>
    value.role_generation_id === effectiveManager?.effective_generation_id
  );
  const managerSwitch = switches.find((value) =>
    value.attempt_id === attemptId && value.role === "manager" &&
    value.old_generation_id === effectiveManager?.effective_generation_id
  );
  const singleAgent = isSingleAgentTask(task);
  const mainCheckout = workspaceMode === "main_checkout";
  const selectedProfile = task.workflow?.selected_profile_revision === undefined &&
      execution?.project_id === task.project_id
    ? execution.profiles.map((profile) => profile.current_revision)
      .find((revision) => revision?.id === task.workflow?.profile_revision_id)
    : task.workflow?.selected_profile_revision;
  const verificationConfig = singleAgent
    ? selectedProfile?.id === task.workflow?.profile_revision_id ? selectedProfile : undefined
    : task.role_settings.filter((setting) => setting.role === verificationRole)
      .sort((a, b) => b.revision - a.revision)[0]?.config;
  const mainControls = controls.filter((value) => value.kind === "main_checkout_verify" &&
    (value.payload.task_id === task.id || (!!attemptId && value.attempt_id === attemptId)));
  const currentMainControls = mainControls.filter((value) =>
    !attemptId || !value.attempt_id || value.attempt_id === attemptId);
  const pendingVerification = currentMainControls.find((value) =>
    !["finished", "cancelled", "rejected", "failed", "expired", "superseded"].includes(value.state));
  const latestVerification = pendingVerification ?? currentMainControls.at(-1);
  const latestVerificationRole = ROLES.find((role) => role === latestVerification?.payload.actor);
  const awaitingNativeEvidence = pendingVerification?.state === "awaiting_native_evidence";
  const functionalVerification = latestVerification?.payload.qualification_contract === "functional-v2";
  const unsettledSession = !!attemptId && sessions.some((session) =>
    session.task_id === task.id && session.attempt_id === attemptId &&
    session.status !== "launch_failed" &&
    !(session.status === "exited" &&
      (session.process_group_quiescent === true || session.process_group_quiescent === 1)));
  const saveWorkspace = () => checkoutCommands.submit("workspace", (operation_id) => ({
    kind: "set_task_workflow", operation_id, task_id: task.id,
    expected_version: task.version,
    selection: {
      family: task.workflow?.family ?? "trip",
      workspace_mode: selectedWorkspace,
      ...(singleAgent ? {
        execution_config_revision_id: task.workflow?.execution_config_revision_id,
        profile_revision_id: task.workflow?.profile_revision_id,
        check_ids: task.workflow?.check_ids ?? [],
      } : {}),
    },
  }));
  const verifyCheckout = async () => {
    setVerificationNotice("");
    const result = await checkoutCommands.submit("verification", (operation_id) => ({
      kind: "verify_main_checkout", operation_id, task_id: task.id,
      expected_version: task.version,
      ...(singleAgent ? {} : { role: verificationRole }),
    }));
    if (result) setVerificationNotice("Verification requested. Refresh to follow its recorded state; no proof is granted by this request.");
  };
  const failedProbe = !!task.workflow?.run?.probe_admission_id &&
    task.workflow?.run?.stage_reason.startsWith(
        "The probe did not prove the profile:",
      ) === true;
  const pendingManagerChange = !!requestedManager && !!effectiveManager &&
    requestedManager.revision !== effectiveManager.revision;
  // The service also accepts a stopping manager whose earlier switch needs
  // recovery; any other unsettled stop would race the old manager.
  const managerReplaceable = generationSettled(managerSession) ||
    (managerSession?.generation_status === "stopping" &&
      managerSwitch?.state === "recovery_required");
  const managerControlCanBeReplaced = !managerControl ||
    managerControl.state === "failed";
  const managerStopQuiescent = managerControl?.kind === "manager_stop" &&
    managerControl.payload.quiescent === true;
  const managerChangeCanStart = managerControlCanBeReplaced ||
    managerStopQuiescent;
  const genericControlsBlocked = !!managerControl;
  const managerControlsAllowed = task.lifecycle !== "awaiting_review";
  const attemptAction = (action: ContinuationAction) =>
    action.binding.task_id === task.id ||
    (typeof action.binding.attempt_id === "string" &&
      action.binding.attempt_id === attemptId);
  const projected = actions.filter(attemptAction);
  // recover_failed_step is absent from both lists so a held step never disables
  // Pause or Cancel here; the service itself refuses Continue for that hold.
  const exactGate = projected.some((action) =>
    [
      "exact_resume",
      "authorize_implementation",
      "migrate_attempt",
      "authorize_additional_explorer",
      "recover_workspace_reservation",
      "retry_graceful_stop",
      "force_stop_exact_process",
      "fresh_accounted_retry",
      "replace_stale_authority",
      "prepare_corrected_runtime",
      "continue_fresh_dispatch",
      "start_managed_legacy_attempt",
      "authorization_required",
    ].includes(action.kind)
  );
  const projectedControlsBlocked = genericControlsBlocked || exactGate ||
    projected.some((action) =>
      [
        "wait_for_exit",
        "wait_for_capacity",
        "wait_for_service",
        "recover_ownership",
      ].includes(action.kind)
    );
  const allows = (controlName: string) =>
    (providerHeld || failureStopPending || failureEligibilityUnknown) && ["continue", "run_next", "retry"].includes(controlName)
      ? false
      : decision
      ? decision.control_policy.allowed_controls.includes(controlName)
      : !projectedControlsBlocked;
  const taskControls: Array<[string, string]> = [
    ["continue", "Continue"],
    ["run_next", task.lifecycle === "ready" ? "Prepare task" : "Run next"],
    ["pause_after_role", "Pause after this step"],
    ["pause_now", "Pause now"],
    ["retry", "Retry"],
    ["cancel", "Cancel"],
  ];
  const unavailableControls = taskControls.filter(([name]) => !allows(name))
    .map(([, label]) => label);
  const actionValue = (action: ContinuationAction, key: string) => {
    const value = action.binding[key];
    return typeof value === "string" ? value : undefined;
  };
  const actionIdentity = (action: ContinuationAction) => {
    const value = action.binding.process_identity;
    return value && typeof value === "object"
      ? value as Record<string, unknown>
      : undefined;
  };
  const actionRole = (action: ContinuationAction) => {
    const role = actionValue(action, "role") ||
      sessions.find((session) =>
        session.id === actionValue(action, "session_id")
      )
        ?.role;
    return role ? roleLabel(role as Session["role"]) : undefined;
  };
  const actionButton = (action: ContinuationAction) => {
    const attemptId = actionValue(action, "attempt_id");
    const recoveryId = actionValue(action, "recovery_id");
    const workspaceId = actionValue(action, "workspace_id");
    const sessionId = actionValue(action, "session_id");
    const runtimeAdmissionId = actionValue(action, "runtime_admission_id");
    const role = actionValue(action, "role");
    const generationId = actionValue(action, "role_generation_id");
    const transcriptEpoch = actionValue(action, "transcript_epoch");
    const processIdentity = actionIdentity(action);
    switch (action.kind) {
      case "authorization_required": {
        const reviewKind = actionValue(action, "review_kind");
        if (action.operation !== "extend_review_budget") return null;
        return (
          <button
            disabled={!action.enabled || !attemptId ||
              (reviewKind !== "plan" && reviewKind !== "code") || !!busy}
            onClick={() =>
              void send("extend_review_budget", {
                attempt_id: attemptId,
                review_kind: reviewKind,
                additional: 1,
              })}
          >
            Allow one more {reviewKind} review
          </button>
        );
      }
      case "exact_resume":
        const restartResume = action.operation === "restart_resume";
        return (
          <button
            className="primary compact"
            disabled={!action.enabled || providerHeld || failureStopPending || !sessionId ||
              (!restartResume && action.operation === "runtime_probe_resume" &&
                (!runtimeAdmissionId || !role)) ||
              !!busy}
            onClick={() =>
              void sendBrowserOperation(
                restartResume
                  ? "restart_resume"
                  : action.operation === "runtime_probe_resume"
                  ? "runtime_probe_resume"
                  : "role_resume",
                restartResume
                  ? { session_ids: [sessionId] }
                  : action.operation === "runtime_probe_resume"
                  ? { admission_id: runtimeAdmissionId, role }
                  : { session_id: sessionId, prompt: "" },
              )}
          >
            {restartResume
              ? "Resume after restart"
              : action.operation === "runtime_probe_resume"
              ? "Resume the verification"
              : "Resume the stopped session"}
          </button>
        );
      case "recover_workspace_reservation":
        return (
          <div className="button-row">
            <button
              disabled={!action.enabled || !attemptId || !workspaceId || !!busy}
              onClick={() =>
                void send("retry_workspace_reservation", {
                  attempt_id: attemptId,
                  workspace_id: workspaceId,
                })}
            >
              Inspect and retry workspace reservation
            </button>
            <button
              className="danger"
              disabled={!action.enabled || !attemptId || !workspaceId || !!busy}
              onClick={() =>
                void send("cancel_workspace_reservation", {
                  attempt_id: attemptId,
                  workspace_id: workspaceId,
                })}
            >
              Verify and cancel reservation
            </button>
          </div>
        );
      case "retry_graceful_stop":
      case "force_stop_exact_process":
        return (
          <button
            className={action.kind === "force_stop_exact_process"
              ? "danger"
              : undefined}
            disabled={!action.enabled || !sessionId || !generationId ||
              !transcriptEpoch || !processIdentity || !!busy}
            onClick={() =>
              void send(action.kind, {
                session_id: sessionId,
                role_generation_id: generationId,
                transcript_epoch: transcriptEpoch,
                process_identity: processIdentity,
              })}
          >
            {action.kind === "retry_graceful_stop"
              ? "Ask it to stop again"
              : "Force stop this process"}
          </button>
        );
      case "continue_fresh_dispatch":
        return (
          <button
            disabled={!action.enabled || !!busy}
            onClick={() => void control("continue")}
          >
            Continue with a new session
          </button>
        );
      case "fresh_accounted_retry":
        return (
          <button
            className="primary compact"
            disabled={!action.enabled || !!busy ||
              (action.operation === "trip_setup_dispatch" &&
                (!attemptId || !role))}
            onClick={() =>
              void (
                action.operation === "trip_setup_dispatch"
                  ? sendBrowserOperation("trip_setup_dispatch", {
                    attempt_id: attemptId,
                    role,
                    fresh_resume_rejection: action.binding,
                  })
                  : control("continue", { resume_rejection: action.binding })
              )}
          >
            {action.operation === "trip_setup_dispatch"
              ? "Start a fresh setup session"
              : "Start a fresh session"}
          </button>
        );
      case "replace_stale_authority":
        return (
          <button onClick={() => onOpenSetup(task.project_id)}>
            Review agent settings
          </button>
        );
      case "prepare_corrected_runtime":
        return (
          <button
            disabled={!action.enabled}
            onClick={() => onOpenSetup(task.project_id)}
          >
            Prepare a new verification
          </button>
        );
      case "start_managed_legacy_attempt":
        return (
          <button
            className="primary compact"
            disabled={!action.enabled || !!busy}
            onClick={() => void send("normalize_legacy_task")}
          >
            Start a fresh attempt
          </button>
        );
      case "refresh_and_reconcile":
        return (
          <button
            disabled={!action.enabled || !!busy}
            onClick={onChanged}
          >
            Refresh to see the current state
          </button>
        );
      // The failed step's form lives only in its exact recovery panel.
      case "recover_failed_step":
        return (
          <button
            disabled={!action.enabled || !attemptId || !recoveryId ||
              !onOpenRecoveryRecord}
            onClick={() => {
              if (attemptId && recoveryId && onOpenRecoveryRecord) {
                setRouteNotice(
                  onOpenRecoveryRecord(attemptId, recoveryId) ?? "",
                );
              }
            }}
          >
            Review the failed step
          </button>
        );
      default:
        return null;
    }
  };

  return (
    <section
      className="panel controls"
      data-attention-target={attemptId ? `attempt:${attemptId}` : undefined}
      tabIndex={-1}
    >
      <header data-attention-target={`workflow_controls:${task.id}`} tabIndex={-1}>
        <h3>Controls</h3>
      </header>
      {(providerHeld || failureStopPending || failureEligibilityUnknown) && <p role="status">
        {failureEligibilityUnknown && !providerHeld && !failureStopPending
          ? "The failed session's stop is recorded, but current continuation eligibility is unavailable. Refresh to check the task controls; no continuation is sent automatically."
          : failureStopPending
          ? "The failed invocation's stop is still pending or unconfirmed. Continue, Run next and Retry remain unavailable."
          : "A provider hold still applies. Inspect the affected session in Activity, confirm its stop, fix the stated cause and release the hold separately before choosing an eligible continuation."}
        {" "}Existing checkout changes, accepted reports and checkpoints are retained. Pause and Cancel follow the task's current control policy.
      </p>}
      <section aria-label="Task workspace">
        <h4>Workspace: {mainCheckout ? "Main checkout" : "Isolated worktree"}</h4>
        {mainCheckout && (
          <>
            {scopeCurrent
              ? <p>Selected checkout: <strong>{checkoutScope.checkout_root}</strong></p>
              : <p className="warning">The current checkout scope is unavailable. Review project paths and task roles, then refresh before authorizing.</p>}
            <p className="hint">
              The writer can edit this checkout, including existing files and uncommitted work.
              App data, credentials and Git metadata remain protected; read-only roles stay read-only.
              Ignored files are outside snapshots, and external editors are not locked.
              Cancel leaves checkout files in place; Accept does not commit or merge them.
            </p>
            {!task.workflow?.checkout_authorized && (
              <div className="warning">
                This checkout needs authorization for its current path, workspace mode and writer policy.
                {task.lifecycle === "backlog"
                  ? " Review the current path, then authorize it with Queue task."
                  : !attemptId
                  ? " Return to draft below, then review and authorize the current scope with Queue task."
                  : " Stop or cancel this attempt before changing its authority; use a new task for the changed scope."}
                {task.workflow?.checkout_authorization_reason && <TechnicalDetails><p>{task.workflow.checkout_authorization_reason}</p></TechnicalDetails>}
              </div>
            )}
            {!terminal && task.lifecycle === "backlog" && scopeCurrent && (
              <label className="toggle">
                <input type="checkbox" checked={consented} disabled={!!busy || checkoutCommands.busy}
                  onChange={(event) => setConsentedScope(event.target.checked ? consentBinding : "")} />
                Allow the agent to edit this project folder when I choose Queue task.
              </label>
            )}
            {checkoutScope && <TechnicalDetails>
              <p>Native policies include provider runtime and system read exceptions. Checkout access is not whole-host secret isolation.</p>
              <pre>{JSON.stringify(checkoutScope, null, 2)}</pre>
            </TechnicalDetails>}
          </>
        )}
        {!mainCheckout && <p className="hint">
          {project && <>Project folder: <strong>{project.repository_path}</strong>. </>}
          LLMRelay creates a separate task folder for the agent. Your project files stay in their original folder.
        </p>}
        {!terminal && !attemptId && (task.workflow || execution) && ["backlog", "ready"].includes(task.lifecycle) && (
          <>
            <label>Workspace mode
              <select value={selectedWorkspace} disabled={!!busy || checkoutCommands.busy}
                onChange={(event) => setWorkspaceChoice({ version: task.version,
                  mode: event.target.value === "main_checkout" ? "main_checkout" : "isolated_worktree" })}>
                <option value="isolated_worktree">Isolated worktree</option>
                <option value="main_checkout">Main checkout</option>
              </select>
            </label>
            <button disabled={!!busy || checkoutCommands.busy || selectedWorkspace === workspaceMode}
              onClick={() => void saveWorkspace()}>Save workspace mode</button>
            <small>Choose the folder before work starts. Changing the folder of a queued task returns it to drafts. Review the new location before you queue it again.</small>
            {mainCheckout && task.lifecycle === "ready" && !task.workflow?.checkout_authorized &&
              <button disabled={!!busy || checkoutCommands.busy || selectedWorkspace !== workspaceMode}
                onClick={() => void saveWorkspace()}>Return to draft to authorize checkout</button>}
            {checkoutCommands.uncertain.has("workspace") && <UncertainRequestNotice changed={checkoutCommands.reviewed.has("workspace")} />}
          </>
        )}
      </section>
      {mainCheckout && !terminal && ["ready", "in_progress"].includes(task.lifecycle) && (
        <section aria-label="Main checkout verification">
          <h4>Verify Main checkout access</h4>
          {!singleAgent && <label>Role to verify
            <select value={verificationRole} disabled={!!busy || checkoutCommands.busy || !!pendingVerification}
              onChange={(event) => {
                const role = ROLES.find((role) => role === event.target.value);
                if (role) {
                  setVerificationRole(role);
                  setVerificationNotice("");
                }
              }}>
              {ROLES.map((role) => <option key={role} value={role}>{roleLabel(role)}</option>)}
            </select>
          </label>}
          <p>{singleAgent ? "Single agent" : roleLabel(verificationRole)} · {verificationConfig
            ? `${verificationConfig.provider} · ${verificationConfig.model} · ${verificationConfig.effort}`
            : "The task's exact selected profile details are unavailable. Refresh this task and inspect Roles if they remain unavailable."}</p>
          <p className="hint">
            {singleAgent
              ? "This uses the selected provider and its installed version for the existing native permission diagnostic in this authorized checkout."
              : "New TRIP verification checks a permitted challenge read and authenticated report in this authorized checkout. Implementer also leaves an owned writer artifact. Retained roles recall the challenge in the same session; Final Verifier starts fresh."}
            {" "}
            It may consume provider quota across multiple requests. Each verification has a
            five-minute deadline; uncertain stops wait for verified exit. LLMRelay does not
            automatically retry, change models or approve hooks.
          </p>
          {!singleAgent && <p className="hint">
            Functional qualification does not attest OS confinement. The
            sandbox, protected roots, read-only roles, and approval
            controls remain configured. Isolated worktree qualification
            cannot authorize this Main checkout.
          </p>}
          {pendingVerification && <p role="status">{pendingVerification.state === "awaiting_native_evidence"
            ? functionalVerification
              ? "Waiting for publication of correlated functional evidence. The service operator must publish this actor's recorded result. The service validates the permitted read, authenticated report, and required recall or writer artifact, then cleans up its owned artifacts. Conversation completion alone does not qualify this checkout."
              : pendingVerification.payload.qualification_contract === undefined
              ? "Waiting for reviewed native permission evidence. A completed conversation alone is not proof. The service operator must review actual native observations; refused or missing observations cannot count as proof. Stop this verification if the required observations are unavailable. This legacy diagnostic retains its original denial interpretation."
              : "The service could not identify this verification format. Refresh and inspect Technical details before continuing; no qualification is established."
            : "Verification is in progress. Review the task's sessions and refresh its recorded state; cancellation uses the ordinary task controls."}</p>}
          {latestVerification?.state === "finished" && functionalVerification && <p role="status">
            Functional evidence was published for {latestVerificationRole ? roleLabel(latestVerificationRole) : "this actor"}.
            {" "}Ordinary work still requires the same current profile, checkout scope, and your approval.
          </p>}
          {latestVerification?.state === "cancelled" && <p role="status">
            Stopped without proof. {latestVerificationRole ? roleLabel(latestVerificationRole) : "This"}
            {" "}verification did not establish Main checkout access.
            Ordinary work still requires current proof for this actor.
          </p>}
          {pendingVerification?.state === "awaiting_native_evidence" && decision?.control_policy.allowed_controls.includes("pause_now") &&
            <button disabled={!!busy || checkoutCommands.busy}
              onClick={() => control("pause_now", { verification_control_id: pendingVerification.id })}>
              Stop verification and keep task paused
            </button>}
          <button disabled={!!busy || checkoutCommands.busy || !scopeCurrent ||
            selectedWorkspace !== workspaceMode ||
            !task.workflow?.checkout_authorized || !verificationConfig || !!pendingVerification || unsettledSession}
            onClick={() => void verifyCheckout()}>Verify Main checkout access</button>
          {verificationNotice && <p role="status">{verificationNotice}</p>}
          {checkoutCommands.uncertain.has("verification") && <UncertainRequestNotice changed={checkoutCommands.reviewed.has("verification")} />}
          {!!mainControls.length && <TechnicalDetails>
            <p>Publication uses the existing capability record-proof command. Functional records use functional-v2; records without that discriminator retain their legacy denial interpretation. The dashboard does not create proof observations.</p>
            <pre>{JSON.stringify(mainControls, null, 2)}</pre>
          </TechnicalDetails>}
        </section>
      )}
      {checkoutCommands.error && <ErrorNotice error={checkoutCommands.error} />}
      {task.lifecycle === "ready" && (
        <p className="hint">
          {mainCheckout
            ? singleAgent
              ? "Prepare task captures the checkout baseline without replacing your files. Single agent work requires its current native permission proof."
              : "Prepare task captures the checkout baseline without replacing your files. Verify Main checkout access for each selected actor; ordinary work requires current functional evidence and the existing workflow approvals."
            : <>Prepare task creates its workspace and pauses before starting an
          agent. Then choose Continue to start this task. Other queued tasks
          stay paused if project pickup is paused.</>}
        </p>
      )}
      {decision && decision.primary_blocker?.message && (
        <p className="hint decision-summary">
          {failedProbe
            ? "This profile probe did not establish admission evidence. Review the recovery steps in its run panel, then choose Cancel to keep its history."
            : setupProblem || decision.primary_blocker.message}{" "}
          <span className="owner">
            Waiting on: {ownerLabel(decision.primary_blocker.owner)}.
          </span>
        </p>
      )}
      {decision && (
        <TechnicalDetails>
          <p>
            {workflowLabel(decision.reason_code)} · {decision.disposition} · owner{" "}
            {ownerLabel(decision.ownership.owner)} · {decision.next_action
              ? `next ${workflowLabel(decision.next_action.operation)}`
              : "no current action"}
          </p>
          {failedProbe && <p>{decision.primary_blocker?.message}</p>}
          {setupProblem && (
            <p>
              {decision.primary_blocker?.message} · project readiness{" "}
              {project?.trip?.readiness ?? "not reported"}
            </p>
          )}
        </TechnicalDetails>
      )}
      {terminal
        ? (
          <p className="hint">
            This task is finished; its history is read-only.
          </p>
        )
        : task.lifecycle === "backlog"
        ? (
          <div className="button-row">
            <button
              className="primary"
              disabled={!!busy || checkoutCommands.busy || !allows("make_ready") ||
                selectedWorkspace !== workspaceMode ||
                (mainCheckout && (!scopeCurrent || !consented))}
              title={decision?.control_policy.disabled_reason_code
                ? setupProblem || decision.primary_blocker?.message ||
                  decision.control_policy.disabled_reason_code
                : !singleAgent && project?.trip?.readiness !== "ready"
                ? projectSetupProblem(project, "task.project_ready")
                : undefined}
              onClick={() => send("make_ready", mainCheckout && scopeCurrent
                ? { checkout_authorization: { scope_hash: checkoutScope.scope_hash } } : {})}
            >
              Queue task
            </button>
            {project &&
              ((!singleAgent && project.trip?.readiness !== "ready") ||
                decision?.next_action?.operation === "inspect_project") &&
              (
                <button
                  onClick={() =>
                    onOpenSetup(
                      decision?.next_action?.binding.project_id || project.id,
                    )}
                >
                  Open project setup
                </button>
              )}
          </div>
        )
        : (
          <div className="button-row">
            <button
              disabled={!!busy || !!pendingVerification || !allows("continue")}
              onClick={() => control("continue")}
            >
              Continue
            </button>
            <button
              disabled={!!busy || !allows("run_next")}
              onClick={() => control("run_next")}
            >
              {task.lifecycle === "ready" ? "Prepare task" : "Run next"}
            </button>
            <button
              disabled={!!busy || !allows("pause_after_role")}
              onClick={() => control("pause_after_role")}
            >
              Pause after this step
            </button>
            {!awaitingNativeEvidence && <button
              disabled={!!busy || !allows("pause_now")}
              onClick={() => control("pause_now")}
            >
              Pause now
            </button>}
            <button
              disabled={!!busy || !allows("retry")}
              onClick={() => control("retry")}
            >
              Retry
            </button>
            <button
              className="danger"
              disabled={!!busy || !allows("cancel")}
              onClick={() => control("cancel")}
            >
              Cancel
            </button>
          </div>
        )}
      {decision && !terminal && task.lifecycle !== "backlog" &&
        unavailableControls.length > 0 && (
        <p className="hint">
          {unavailableControls.length === taskControls.length
            ? "None of these controls is available right now"
            : `Not available right now: ${unavailableControls.join(", ")}`}
          {decision.primary_blocker?.message
            ? ", because of what the task is waiting on above."
            : ". LLMRelay does not offer them in the task's current state; refresh if this looks out of date."}
        </p>
      )}
      {!terminal && task.lifecycle !== "backlog" && !singleAgent && (
        <div className="inline-form" data-attention-target={`manager_change:${task.id}`} tabIndex={-1}>
          <strong>Manager</strong>
          <small>
            {effectiveManager
              ? `Active: ${effectiveManager.config.provider} · ${effectiveManager.config.model} · ${effectiveManager.config.effort}`
              : "No manager is active yet"}
            {pendingManagerChange && requestedManager
              ? ` · Requested change (not active yet): ${requestedManager.config.provider} · ${requestedManager.config.model} · ${requestedManager.config.effort}`
              : ""}
          </small>
          <TechnicalDetails>
            <p>
              requested revision {requestedManager?.revision ?? "none"}{" "}
              · effective revision {effectiveManager?.revision ?? "none"}
              {managerSession ? ` · session ${managerSession.status}` : ""}
            </p>
          </TechnicalDetails>
          {managerControl && (
            <small
              className={managerControl.state === "failed"
                ? "error"
                : "badge waiting"}
            >
              {managerControl.kind === "manager_stop"
                ? "Manager stop"
                : "Manager change"} ·{" "}
              {managerControl.state.replaceAll("_", " ")}
              {typeof managerControl.payload.next_action === "string"
                ? ` · ${managerControl.payload.next_action}`
                : ""}
            </small>
          )}
          {managerSwitch && (
            <small className="badge waiting">
              Manager replacement: {managerSwitch.state.replaceAll("_", " ")}.
            </small>
          )}
          {task.lifecycle === "awaiting_review" && (
            <small className="badge waiting">
              Your review decides this result. A requested manager change
              applies only to future work; it cannot restart or replace the
              manager, or rerun final review from here.
            </small>
          )}
          <div className="button-row">
            {managerControlsAllowed && managerControlCanBeReplaced &&
              managerSession && (
              <button
                disabled={!!busy}
                onClick={() => control("stop_manager")}
              >
                Stop manager
              </button>
            )}
            {managerControlsAllowed &&
              managerControl?.kind === "manager_stop" &&
              managerControl.state === "held" && (
              <button
                disabled={!!busy}
                onClick={() => control("continue_manager")}
              >
                Continue manager
              </button>
            )}
            {managerControlsAllowed && managerChangeCanStart &&
              pendingManagerChange && requestedManager && !managerReplaceable &&
              (
                <small className="hint">
                  The manager is still stopping. Changing it becomes available
                  once LLMRelay confirms the current manager has fully stopped.
                </small>
              )}
            {managerControlsAllowed && managerChangeCanStart &&
              pendingManagerChange && requestedManager && managerReplaceable &&
              (
                <>
                  <button
                    disabled={!!busy}
                    onClick={() =>
                      control("change_manager_safe_boundary", {
                        settings_revision: requestedManager.revision,
                      })}
                  >
                    Change manager at safe boundary
                  </button>
                  <button
                    className="danger"
                    disabled={!!busy}
                    onClick={() =>
                      control("change_manager_interrupt", {
                        settings_revision: requestedManager.revision,
                      })}
                  >
                    Interrupt and change manager
                  </button>
                </>
              )}
          </div>
        </div>
      )}
      {projected.length > 0 && (
        <section
          className="continuation-actions"
          aria-label="Current recovery actions"
        >
          <h4>What can happen next</h4>
          {projected.map((action, index) => (
            <article
              className="review-row"
              key={`${action.kind}:${action.operation}:${index}`}
              data-attention-target={typeof action.binding.session_id ===
                  "string"
                ? `session:${action.binding.session_id}`
                : undefined}
              tabIndex={-1}
            >
              <div className="continuation-copy">
                <strong>
                  {action.kind === "exact_resume" &&
                      action.operation === "runtime_probe_resume"
                    ? "Verification is ready to finish"
                    : actionTitles[action.kind] || "Next step"}
                  {actionRole(action) ? ` · ${actionRole(action)}` : ""}
                </strong>
                <span>{action.reason}</span>
                {action.waiting_for && (
                  <small>Waiting for {action.waiting_for}.</small>
                )}
                {action.deadline_at && (
                  <small>
                    Stops being retried automatically at{" "}
                    {new Date(action.deadline_at).toLocaleString()}.
                  </small>
                )}
                {action.accounting_note && (
                  <small>{action.accounting_note}</small>
                )}
                {!action.enabled && action.owner !== "service" && (
                  <small>
                    Not available right now. Waiting on:{" "}
                    {ownerLabel(action.owner)}.
                  </small>
                )}
              </div>
              <div className="continuation-action">{actionButton(action)}</div>
            </article>
          ))}
        </section>
      )}
      {routeNotice && <p className="hint" role="status">{routeNotice}</p>}
      {requestNotice && <p role="status">{requestNotice}</p>}
      {error && <ErrorNotice error={error} />}
      <small className="hint">
        {terminal
          ? "Completed and cancelled tasks cannot be resumed or changed."
          : failureEligibilityUnknown && !providerHeld && !failureStopPending
          ? "After confirmed settlement and release, current service eligibility is still required before choosing a continuation. Refresh to check it."
          : providerHeld || failureStopPending
          ? "Continuation remains unavailable until the service confirms settlement and the provider hold is cleared. Releasing a hold sends no input; Pause and Cancel retain their existing policy."
          : decision?.reason_code === "workflow.review_budget_exhausted"
          ? "The saved candidate still needs code review, and this attempt has reached its review limit. Leave it held to inspect the work, or choose Cancel to stop the task and keep its history."
          : decision?.reason_code === "workflow.review_session_exited"
          ? "Use Resume the stopped session above to continue the existing review. Continue and Retry do not recover this session."
          : task.lifecycle === "backlog" && singleAgent
          ? "Queue task checks this task's Single agent selection and that its agent profile is admitted for the project, then queues it."
          : singleAgent
          ? "Continue resumes automatic work. Cancel stops this Single agent run and keeps its history. Accepting or reworking a result happens in the run panel above."
          : task.lifecycle === "backlog"
          ? project?.trip?.readiness === "ready"
            ? "Queue task checks the task and all six agent roles, then queues it. Queued tasks start automatically when an agent slot is free."
            : projectSetupProblem(project, "task.project_ready")
          : "Continue resumes automatic work. Pause after this step lets the current agent finish first. Cancel stops the task. Controls may take a moment while LLMRelay confirms each agent has stopped."}
      </small>
    </section>
  );
}
