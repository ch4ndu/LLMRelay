import { localTime } from "../localTime";
import { FindingKnowledgeSource, knowledgeFindingText } from "./TaskReports";
import { TaskKnowledgePanel } from "./KnowledgeSelector";
import { SaveKnowledgeSource } from "./Knowledge";
import { ErrorNotice, TechnicalDetails } from "./ErrorNotice";
import {
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
  useEffect,
  useRef,
  useState,
} from "react";
import {
  ApiError,
  assertMutationEpoch,
  captureMutationEpoch,
  command,
  operation,
  reuseOperationIdentity,
  taskActivity,
  conversationRead,
} from "../api";
import {
  type AppState,
  type CmuxKeyboardControlAction,
  type CmuxKeyboardControlOutcome,
  type CmuxSessionSurface,
  type CmuxViewOutcome,
  type PermissionRequest,
  type Role,
  roleLabel,
  ROLES,
  type Session,
  type Task,
  type TaskSources,
  type TaskAction,
  type TaskProgress,
  workflowLabel,
} from "../types";
import {
  isSingleAgentTask,
  ownerLabel,
  projectSetupProblem,
  WorkflowControls,
} from "./WorkflowControls";
import {
  currentPlanDecision,
  currentPlanView,
  type PlanView,
  ReviewPanel,
} from "./ReviewPanel";
import { RoleSettings } from "./RoleSettings";
import { RecoveryPanel } from "./RecoveryPanel";
import { GuidanceRecovery } from "./GuidanceRecovery";
import { WorkSummary } from "./WorkSummary";
import { ServiceCheckPermissionActions } from "./ApprovalInbox";
import { MarkdownContent } from "./MarkdownContent";
import { type AttemptTarget, guidanceState } from "./AttentionInbox";
import { ActivityTimeline } from "./ActivityTimeline";
import {
  ObservedUsageDetails,
  SessionTree,
  useSessionAccess,
} from "./SessionTree";
import { StatusBadge, taskStatus, taskSteps } from "./TaskBoard";
import { useDialogFocus } from "../useDialogFocus";
import { useTaskContent } from "../useTaskContent";
import { PlanViewer } from "./PlanViewer";
import { withStorageLock } from "../storageCoordination";
import {
  CurrentInputReport,
  inputAuthor,
  outcomeLabel,
  ReportList,
} from "./TaskReports";

export type TaskTab = "overview" | "changes" | "checks" | "roles" | "activity";
const TABS: Array<{ id: TaskTab; label: string }> = [
  { id: "overview", label: "Overview" },
  { id: "changes", label: "Changes" },
  { id: "checks", label: "Checks" },
  { id: "roles", label: "Roles" },
  { id: "activity", label: "Activity" },
];

type TaskCommandIdentity = { body: string; id: string };

function readTaskJournal(storageKey: string): Map<string, TaskCommandIdentity> {
  const invalid = (cause?: unknown) => new Error(
    "Saved task requests could not be read. Refresh and check their outcomes before retrying.",
    { cause },
  );
  let entries: unknown;
  try {
    const raw = localStorage.getItem(storageKey);
    if (raw === null) return new Map();
    entries = JSON.parse(raw);
  } catch (cause) {
    throw invalid(cause);
  }
  if (!Array.isArray(entries)) throw invalid();
  const journal = new Map<string, TaskCommandIdentity>();
  for (const entry of entries) {
    if (!Array.isArray(entry) || entry.length !== 2) throw invalid();
    const [key, identity] = entry;
    if (
      typeof key !== "string" || !key.trim() || journal.has(key) ||
      !identity || typeof identity !== "object" ||
      typeof identity.id !== "string" || !identity.id.trim() ||
      typeof identity.body !== "string"
    ) throw invalid();
    let body: unknown;
    try {
      body = JSON.parse(identity.body);
    } catch {
      throw invalid();
    }
    if (!body || typeof body !== "object" || Array.isArray(body) ||
      !("kind" in body) || typeof body.kind !== "string" ||
      !body.kind.trim()) throw invalid();
    journal.set(key, { id: identity.id, body: identity.body });
  }
  return journal;
}

function writeTaskJournal(
  storageKey: string,
  journal: Map<string, TaskCommandIdentity>,
): void {
  try {
    localStorage.setItem(storageKey, JSON.stringify([...journal]));
  } catch (cause) {
    throw new Error(
      "Your task request could not be saved for recovery. Check browser storage, then refresh and check the outcome before retrying.",
      { cause },
    );
  }
}

function PhaseProgress({ task }: { task: Task }) {
  const { steps, current } = taskSteps(task);
  if (current < 0) return null;
  return (
    <ol className="phase-progress" aria-label="Progress">
      {steps.map((step, index) => {
        const state = index < current
          ? "complete"
          : index === current
          ? "current"
          : "upcoming";
        return (
          <li
            key={step}
            className={state}
            aria-current={state === "current" ? "step" : undefined}
          >
            <span className="phase-dot" aria-hidden="true">{index + 1}</span>
            <span>
              {step}
              <span className="visually-hidden">
                {state === "complete"
                  ? " (done)"
                  : state === "current"
                  ? " (current step)"
                  : " (not started)"}
              </span>
            </span>
          </li>
        );
      })}
    </ol>
  );
}

const responsibleLabel = (progress: TaskProgress) => {
  switch (progress.responsible) {
    case "you":
      return "You";
    case "agent":
      return progress.responsible_role
        ? roleLabel(progress.responsible_role)
        : "The agent";
    case "external":
      return "Another task or service";
    default:
      return "LLMRelay";
  }
};

const activityLabel: Record<TaskProgress["activity"], string> = {
  no_live_agent: "No agent is running for this task.",
  agent_live_idle: "An agent is running; no newer workflow step is recorded.",
  agent_active_without_progress:
    "An agent is running and producing activity; no newer workflow step is recorded.",
};

/** Who the task waits on, since when, and whether anything is advancing. */
function ProgressFacts({ progress }: { progress: TaskProgress }) {
  return (
    <>
      <dl className="progress-facts">
        <dt>Waiting on</dt>
        <dd>{responsibleLabel(progress)}</dd>
        {progress.next_operation && (
          <>
            <dt>Next step</dt>
            <dd>{workflowLabel(progress.next_operation)}</dd>
          </>
        )}
        {progress.waiting_since && (
          <>
            <dt>Waiting since</dt>
            <dd>
              <time dateTime={progress.waiting_since}>
                {localTime(progress.waiting_since)}
              </time>
            </dd>
          </>
        )}
        {progress.last_meaningful_at && (
          <>
            <dt>Last recorded step</dt>
            <dd>
              <time dateTime={progress.last_meaningful_at}>
                {localTime(progress.last_meaningful_at)}
              </time>
            </dd>
          </>
        )}
      </dl>
      <p className="hint">{activityLabel[progress.activity]}</p>
      <TechnicalDetails>
        <pre>
          {JSON.stringify(
            {
              reason_code: progress.reason_code,
              last_event: progress.last_meaningful_event,
              last_agent_activity_at: progress.last_agent_activity_at,
            },
            null,
            2,
          )}
        </pre>
      </TechnicalDetails>
    </>
  );
}

export function TaskDetail(
  {
    task,
    state,
    selectedRecoveryId,
    settingsFocus,
    planRequest,
    tab: controlledTab,
    returnFocus,
    onTabChange,
    onClose,
    onChanged,
    onOpenSetup = () => {},
    onOpenConversation,
    onTaskAction,
    onOpenRecoveryRecord,
    onOpenPermission,
    onViewCmuxSession = async () => {
      throw new Error("persistent cmux presentation is not available");
    },
    onSetCmuxKeyboardControl = async () => {
      throw new Error("persistent cmux keyboard control is not available");
    },
    onDiscardCmuxSurface = async () => {
      throw new Error("persistent cmux discard is not available");
    },
  }: {
    task: Task;
    state: AppState;
    selectedRecoveryId?: string;
    /** A fresh object each time an attention item opens a role's settings. */
    settingsFocus?: { role: Role; settings_revision: number };
    /** A fresh object each time an attention item asks to open its plan. */
    planRequest?: AttemptTarget;
    tab?: TaskTab;
    returnFocus?: RefObject<HTMLElement | null>;
    onTabChange?: (tab: TaskTab) => void;
    onClose: () => void;
    onChanged: () => void;
    onOpenSetup?: (projectId: string) => void;
    onOpenConversation?: (projectId: string, conversationId: string) => void;
    /** Opens `itemId`, or the action's primary item, exactly. */
    onTaskAction?: (action: TaskAction, itemId?: string) => void;
    /** Opens this task's exact recovery record, or returns why it cannot. */
    onOpenRecoveryRecord?: (
      attemptId: string,
      recoveryId: string,
    ) => string | undefined;
    onOpenPermission?: (request: PermissionRequest) => void;
    onViewCmuxSession?: (sessionId: string) => Promise<CmuxViewOutcome>;
    onSetCmuxKeyboardControl?: (
      sessionId: string,
      surface: CmuxSessionSurface,
      action: CmuxKeyboardControlAction,
    ) => Promise<CmuxKeyboardControlOutcome>;
    onDiscardCmuxSurface?: (
      sessionId: string,
      surfaceRouteId: string,
      operationId: string,
    ) => Promise<CmuxViewOutcome>;
  },
) {
  const [sources, setSources] = useState<TaskSources>();
  const [sourcesError, setSourcesError] = useState("");
  const [sourcesRetry, setSourcesRetry] = useState(0);
  useEffect(() => {
    let cancelled = false;
    setSources(undefined); setSourcesError("");
    void conversationRead({ action: "task_sources", project_id: task.project_id, task_id: task.id }).then((result) => {
      if (cancelled) return;
      if (result.project_id !== task.project_id || result.task_id !== task.id ||
        (result.conversation_source && result.conversation_source.bundle.project_id !== task.project_id)) {
        throw new Error("Saved source ownership could not be confirmed for this task. Refresh to try again.");
      }
      setSources(result);
    }).catch((cause: unknown) => { if (!cancelled) setSourcesError(cause instanceof Error ? cause.message : String(cause)); });
    return () => { cancelled = true; };
  }, [task.project_id, task.id, sourcesRetry]);
  const currentSources = sources?.task_id === task.id && sources.project_id === task.project_id ? sources : undefined;
  const frozenSource = currentSources?.conversation_source;
  const [localTab, setLocalTab] = useState<TaskTab>("overview");
  // A role-settings route shows Roles in the same render, so the focus that
  // follows the route finds the role; choosing any tab ends that override.
  const [rolesFocus, setRolesFocus] = useState(settingsFocus);
  const [seenFocus, setSeenFocus] = useState(settingsFocus);
  if (settingsFocus !== seenFocus) {
    setSeenFocus(settingsFocus);
    setRolesFocus(settingsFocus);
  }
  const [planView, setPlanView] = useState<PlanView>();
  const planOpener = useRef<HTMLElement | null>(null);
  const openPlan = (view: PlanView) => {
    planOpener.current = document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;
    setPlanView(view);
  };
  const [planRequestProblem, setPlanRequestProblem] = useState("");
  // Only the plan the request names opens, and it is labelled with its
  // decision only when that decision's own request names it too. Once open,
  // PlanViewer withdraws it if the task moves on. Later renders of the same
  // request never reopen it.
  useEffect(() => {
    if (!planRequest) return;
    const attempt = task.active_attempt;
    const requested = attempt?.id === planRequest.attempt_id &&
      attempt.phase === planRequest.phase &&
      (attempt.plan_hash ?? null) === planRequest.plan_hash;
    const decision = currentPlanDecision(
      task,
      state.continuation_actions || [],
    );
    const view = requested
      ? currentPlanView(
        task,
        decision?.phase === planRequest.phase ? decision : undefined,
      )
      : undefined;
    if (view) {
      setPlanRequestProblem("");
      openPlan(view);
    } else {
      setPlanRequestProblem(
        requested
          ? "The plan for this request is not included in the current task details, so it cannot be shown. Refresh to check again."
          : "This request refers to a different plan than the task now shows. Refresh to review the current request.",
      );
    }
  }, [planRequest]);
  const nextAction = state.task_actions?.find((action) =>
    action.task_id === task.id
  );
  const waitingPermissions = state.permission_requests.filter((request) =>
    request.actionable && request.task_id === task.id
  ).sort((left, right) => left.created_at.localeCompare(right.created_at));
  const headerPermission = nextAction?.action.kind === "review_request"
    ? undefined
    : waitingPermissions[0];
  const tab = settingsFocus && rolesFocus === settingsFocus
    ? "roles"
    : controlledTab ?? localTab;
  const chooseTab = (next: TaskTab) => {
    setRolesFocus(undefined);
    if (onTabChange) onTabChange(next);
    else setLocalTab(next);
  };
  const [recoveryFocus, setRecoveryFocus] = useState<{ tab: TaskTab; target: string }>();
  const openRecoveryControls = (managerChange = false) => {
    chooseTab("overview");
    setRecoveryFocus({ tab: "overview", target: `${managerChange ? "manager_change" : "workflow_controls"}:${task.id}` });
  };
  const openRecoveryRole = (session: Session) => {
    const role = ROLES.find((value) => value === session.role);
    if (!role || session.setup_operation_id || role === "explorer") return;
    chooseTab("roles");
    setRecoveryFocus({ tab: "roles", target: `role_settings:${task.id}:${role}` });
  };
  const [dependency, setDependency] = useState("");
  const [integrationRefs, setIntegrationRefs] = useState<Record<string, string>>({});
  const [answer, setAnswer] = useState("");
  const [error, setError] = useState("");
  const [deleteVersion, setDeleteVersion] = useState<number | null>(null);
  const [queueBusy, setQueueBusy] = useState(false);
  const queueGuard = useRef(false);
  const queueRequestPending = useRef(false);
  const currentTaskVersion = useRef(task.version);
  currentTaskVersion.current = task.version;
  useEffect(() => {
    setDeleteVersion(null);
    if (!queueRequestPending.current) {
      setQueueBusy(false);
      queueGuard.current = false;
    }
  }, [task.id, task.version]);
  const dialog = useRef<HTMLElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const trapTab = useDialogFocus(dialog, closeButton, onClose, returnFocus);
  useEffect(() => {
    if (!recoveryFocus || tab !== recoveryFocus.tab) return;
    const target = [...(dialog.current?.querySelectorAll<HTMLElement>("[data-attention-target]") ?? [])]
      .find((element) => element.dataset.attentionTarget === recoveryFocus.target);
    target?.focus();
    target?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [recoveryFocus, tab]);
  const operationStorageKey = `llmrelay.task.operations.${task.id}`;
  const commandIdentities = useRef(new Map<string, TaskCommandIdentity>());
  const requestLifetime = useRef(new AbortController());
  const attempt = task.active_attempt;
  const singleAgent = isSingleAgentTask(task);
  const singleAgentRun = singleAgent ? task.workflow?.run ?? null : null;
  const project = state.projects.find((item) => item.id === task.project_id);
  const terminal = task.archived ||
    task.lifecycle === "done" || task.lifecycle === "cancelled";
  const dependenciesEditable = !terminal && !attempt &&
    ["backlog", "ready"].includes(task.lifecycle);
  const dependentTasks = state.tasks.filter((other) =>
    other.dependencies.some((item) => item.task_id === task.id)
  );
  const taskSessions = state.active_sessions.filter((session) =>
    session.task_id === task.id
  );
  const currentSessions = taskSessions.filter((session) =>
    session.attempt_id === attempt?.id
  );
  const access = useSessionAccess(taskSessions, {
    onView: onViewCmuxSession,
    onSetKeyboardControl: onSetCmuxKeyboardControl,
    onDiscard: onDiscardCmuxSurface,
    onChanged,
  });
  const liveSession = currentSessions.find((session) =>
    session.status === "running"
  );
  const status = taskStatus(task, { project, sessions: state.active_sessions });
  const failedProbe = !!task.workflow?.run?.probe_admission_id &&
    task.workflow?.run?.stage_reason.startsWith(
        "The probe did not prove the profile:",
      ) === true;
  // The reply form exists only for the host's Answer question item, and it
  // writes only to that item's exact session; a generic wait never opens it.
  const question = terminal
    ? undefined
    : state.attention.find((item) =>
      item.action?.kind === "answer_question" &&
      item.target?.kind === "session" &&
      item.target.task_id === task.id &&
      item.target.attempt_id === attempt?.id
    );
  const questionTarget = question?.target?.kind === "session"
    ? question.target
    : undefined;
  const questionSession = questionTarget &&
    state.active_sessions.find((session) =>
      session.id === questionTarget.session_id &&
      session.role_generation_id === questionTarget.role_generation_id &&
      session.status === "running"
    );
  const waitingForInput = !terminal && task.attention === "needs_input";
  const resultDecision = !!singleAgentRun?.result?.candidate_hash &&
    (singleAgentRun.stage === "awaiting_selected_checks" ||
      singleAgentRun.stage === "awaiting_human" ||
      singleAgentRun.available_actions.some((action) =>
        ["authorize_check", "accept_result", "request_rework"].includes(action)
      ));
  const needsAnswer = !failedProbe &&
    (!!question || (waitingForInput && !resultDecision));
  const { content, error: contentError, reload: reloadContent } =
    useTaskContent(
      task,
      tab === "activity" || needsAnswer,
    );
  const currentInput = content?.current_input;
  const askedBy = currentInput?.state === "available"
    ? inputAuthor(currentInput)
    : undefined;
  const [commentDraft, setCommentDraft] = useState("");
  const [editGuidance, setEditGuidance] = useState<string>();
  const [editBody, setEditBody] = useState("");
  const [activityPage, setActivityPage] = useState<
    import("../types").TaskActivityPage
  >();
  const [activityError, setActivityError] = useState("");
  const activityEpoch = useRef(0);
  const activityLoad = useRef(false);
  const activityRefresh = useRef(false);
  const activityTask = useRef(task.id);
  activityTask.current = task.id;
  const interactionPending = useRef(new Set<string>());
  const draftVersion = useRef(0);
  const [interactionBusy, setInteractionBusy] = useState(false);
  const draftRef = useRef({
    task: task.id,
    comment: commentDraft,
    edit: editBody,
  });
  draftRef.current = { task: task.id, comment: commentDraft, edit: editBody };
  useEffect(() => {
    const controller = new AbortController();
    requestLifetime.current = controller;
    activityEpoch.current += 1;
    activityLoad.current = false;
    activityRefresh.current = false;
    setActivityPage(undefined);
    setActivityError("");
    setCommentDraft("");
    setEditGuidance(undefined);
    setInteractionBusy(false);
    queueGuard.current = false;
    queueRequestPending.current = false;
    setQueueBusy(false);
    try {
      commandIdentities.current = readTaskJournal(operationStorageKey);
    } catch (cause) {
      commandIdentities.current = new Map();
      setError(cause instanceof Error ? cause.message : String(cause));
    }
    return () => {
      controller.abort();
      activityEpoch.current += 1;
    };
  }, [task.id]);
  const refreshActivity = async () => {
    if (activityLoad.current) {
      activityRefresh.current = true;
      return;
    }
    activityLoad.current = true;
    const epoch = activityEpoch.current;
    const taskId = task.id;
    try {
      const page = await taskActivity(taskId);
      if (epoch !== activityEpoch.current || activityTask.current !== taskId) {
        return;
      }
      setActivityPage((prior) => {
        if (!prior || !page.events.some((event) =>
          prior.events.some((older) => older.id === event.id)
        )) return page;
        const events = [...page.events, ...(prior?.events || [])];
        return {
          ...page,
          next_cursor: prior.next_cursor,
          events: events.filter((event, index) =>
            events.findIndex((other) => other.id === event.id) === index
          ),
        };
      });
      setActivityError("");
    } catch (cause) {
      if (epoch === activityEpoch.current && activityTask.current === taskId) {
        setActivityError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      if (epoch === activityEpoch.current && activityTask.current === taskId) {
        activityLoad.current = false;
        if (activityRefresh.current) {
          activityRefresh.current = false;
          void refreshActivity();
        }
      }
    }
  };
  useEffect(() => {
    if (tab === "activity") void refreshActivity();
  }, [task.id, state.history, tab]);
  const loadOlderActivity = async () => {
    const cursor = activityPage?.next_cursor;
    if (!cursor || activityLoad.current) return;
    activityLoad.current = true;
    const epoch = activityEpoch.current;
    const taskId = task.id;
    try {
      const page = await taskActivity(taskId, cursor);
      if (epoch !== activityEpoch.current || activityTask.current !== taskId) {
        return;
      }
      setActivityPage((prior) => {
        if (!prior || prior.next_cursor !== cursor) return prior;
        const events = [...prior.events, ...page.events];
        return {
          ...page,
          events: events.filter((event, index) =>
            events.findIndex((other) => other.id === event.id) === index
          ),
        };
      });
      setActivityError("");
    } catch (cause) {
      if (epoch === activityEpoch.current && activityTask.current === taskId) {
        setActivityError(cause instanceof Error ? cause.message : String(cause));
      }
    } finally {
      if (epoch === activityEpoch.current && activityTask.current === taskId) {
        activityLoad.current = false;
        if (activityRefresh.current) {
          activityRefresh.current = false;
          void refreshActivity();
        }
      }
    }
  };
  const executeTaskRequest = async (
    key: string,
    body: Record<string, unknown>,
    interaction: boolean,
    send: (request: never, mutationEpoch: number) => Promise<unknown> =
      (request, mutationEpoch) => command(request, false, mutationEpoch),
    savedRequest?: TaskCommandIdentity,
  ) => {
    const signal = requestLifetime.current.signal;
    const taskId = task.id;
    const requestEpoch = activityEpoch.current;
    const currentView = () => !signal.aborted &&
      activityTask.current === taskId && activityEpoch.current === requestEpoch;
    if (!currentView() || (interaction && interactionPending.current.has(key))) {
      return false;
    }
    if (interaction) {
      interactionPending.current.add(key);
      setInteractionBusy(true);
    }
    try {
      const mutationEpoch = captureMutationEpoch(savedRequest?.id);
      const publish = () => {
        assertMutationEpoch(mutationEpoch, savedRequest?.id);
        const journal = readTaskJournal(operationStorageKey);
        const prior = journal.get(key);
        if (savedRequest) {
          if (currentView()) commandIdentities.current = journal;
          if (prior?.id !== savedRequest.id || prior.body !== savedRequest.body) {
            throw new Error(
              "This saved request changed or was already reconciled in another window. Refresh and check its outcome before submitting again.",
            );
          }
          return {
            identity: savedRequest,
            request: JSON.parse(savedRequest.body) as Record<string, unknown>,
            unresolvedReplay: true,
          };
        }
        if (interaction && prior && prior.body !== JSON.stringify(body)) {
          throw new Error(
            "An earlier request is unresolved. Refresh and check its outcome before changing this submission.",
          );
        }
        const { id, request } = reuseOperationIdentity(prior, body);
        const identity = { id, body: JSON.stringify(request) };
        journal.set(key, identity);
        writeTaskJournal(operationStorageKey, journal);
        if (currentView()) commandIdentities.current = journal;
        return { identity, request, unresolvedReplay: prior?.id === id };
      };
      const published = key
        ? await withStorageLock(operationStorageKey, publish, signal)
        : (() => {
          const { id, request } = reuseOperationIdentity(undefined, body);
          return {
            identity: { id, body: JSON.stringify(request) },
            request,
            unresolvedReplay: false,
          };
        })();
      if (!published || !currentView()) return false;
      const settle = () => withStorageLock(operationStorageKey, () => {
        const journal = readTaskJournal(operationStorageKey);
        const saved = journal.get(key);
        if (saved?.id !== published.identity.id ||
          saved.body !== published.identity.body) return;
        journal.delete(key);
        writeTaskJournal(operationStorageKey, journal);
        if (currentView()) commandIdentities.current = journal;
      });
      try {
        await send({
          ...published.request,
          operation_id: published.identity.id,
        } as never, mutationEpoch);
      } catch (cause) {
        if (key && cause instanceof ApiError && !cause.ambiguous &&
          (!published.unresolvedReplay || cause.terminalRefusal)) {
          try {
            await settle();
          } catch {
            // Preserve the saved evidence and report the original refusal.
          }
        }
        throw cause;
      }
      // A sent request settles only its own entry, even after navigation.
      if (key) await settle();
      if (!currentView()) return false;
      setError("");
      onChanged();
      return true;
    } catch (cause) {
      if (!currentView()) return false;
      setError(cause instanceof Error ? cause.message : String(cause));
      onChanged();
      return false;
    } finally {
      if (interaction) {
        interactionPending.current.delete(key);
        if (currentView()) setInteractionBusy(false);
      }
    }
  };
  const apply = async (body: Record<string, unknown>) => {
    const interaction = ["edit_guidance", "cancel_guidance", "add_task_comment"]
      .includes(String(body.kind));
    const key = interaction
      ? `${String(body.kind)}:${task.id}:${
        String(body.guidance_id || "comment-draft")
      }`
      : body.kind === "trip"
      ? `${String(body.action)}:${
        String(body.attempt_id || body.task_id || "")
      }:${String(body.check_id || "")}`
      : body.kind === "archive"
      ? `archive:${task.id}:${task.version}`
      : [
          "delete_draft_task",
          "add_dependency",
          "remove_dependency",
          "record_integration",
        ].includes(String(body.kind))
      ? `${String(body.kind)}:${task.id}:${task.version}:${
        String(body.depends_on_task_id || "")
      }`
      : "";
    return executeTaskRequest(key, body, interaction);
  };
  const queueMutation = async (body: Record<string, unknown>) => {
    if (queueGuard.current) return;
    const signal = requestLifetime.current.signal;
    const taskId = task.id;
    queueGuard.current = true;
    queueRequestPending.current = true;
    setQueueBusy(true);
    let applied = false;
    try {
      applied = await apply(body);
    } catch (cause) {
      if (signal.aborted || activityTask.current !== taskId) return;
      setError(cause instanceof Error ? cause.message : String(cause));
    }
    if (signal.aborted || activityTask.current !== taskId) return;
    queueRequestPending.current = false;
    if (!applied || currentTaskVersion.current !== task.version) {
      queueGuard.current = false;
      setQueueBusy(false);
    }
    if (applied && body.kind === "delete_draft_task") {
      onClose();
    }
  };
  const addDependency = () =>
    queueMutation({
      kind: "add_dependency",
      task_id: task.id,
      depends_on_task_id: dependency,
      expected_version: task.version,
    });
  const sendAnswer = async () => {
    if (!questionSession) return;
    const sent = await apply({
      kind: "guidance",
      task_id: task.id,
      role_generation_id: questionSession.role_generation_id,
      expected_version: task.version,
      body: answer,
    });
    if (sent) setAnswer("");
  };
  const checks = state.checks.filter((value) =>
    value.attempt_id === attempt?.id
  );
  const selectedChecks = (state.trip_task_verification || []).filter((value) =>
    value.attempt_id === attempt?.id
  );
  const checkApprovalPending = !singleAgent &&
    selectedChecks.some((selection) =>
      selection.authorization.action_state === "actionable" &&
      !selection.authorization.authorized
    );
  const showInputReport = needsAnswer &&
    (!checkApprovalPending || !!question ||
      currentInput?.state === "available");
  const historicalSuites = state.check_suites.filter((value) =>
    value.project_id === task.project_id
  );
  const tripChecks = state.trip_checks || [];
  const tripExplorer = state.trip_explorer || [];
  const tripLanes = state.trip_lanes || [];
  const continuationActions = state.continuation_actions || [];
  const taskDecisions = state.decisions.filter((decision) =>
    decision.subject.task_id === task.id
  );
  const workflowDecision = taskDecisions.find((decision) =>
    !decision.reason_code.startsWith("restart.")
  );
  const waitingBlocker = !terminal
    ? taskDecisions.find((decision) => decision.primary_blocker?.message)
      ?.primary_blocker
    : undefined;
  const waitingReason = waitingBlocker?.message;
  const retryOffered = !!workflowDecision?.control_policy.allowed_controls
    .includes("retry");
  const resumeOffered = !!singleAgentRun?.resume &&
    singleAgentRun.available_actions.includes("resume_run");
  const selectedCheckCount = singleAgentRun?.selected_check_ids.length ??
    task.workflow?.check_ids.length ?? 0;
  let singleAgentVerification: string;
  if (!singleAgentRun) {
    const selection = task.lifecycle === "ready" ? "queued task" : "draft";
    singleAgentVerification = selectedCheckCount
      ? `${selectedCheckCount} ${
        selectedCheckCount === 1 ? "check is" : "checks are"
      } selected for this ${selection}. Not run yet; no run has started.`
      : `No checks are selected for this ${selection}. No run has started.`;
  } else if (!selectedCheckCount) {
    singleAgentVerification = terminal
      ? "No checks were selected for this run."
      : "No checks are selected for this run. Your review of the result is the only verification.";
  } else {
    const passed = singleAgentRun.checks.filter((check) =>
      check.latest_run_passed === true
    ).length;
    const recorded = singleAgentRun.checks.filter((check) =>
      check.latest_run_passed !== null
    ).length;
    singleAgentVerification =
      `${passed} of ${selectedCheckCount} selected checks passed on the captured result.`;
    if (terminal) {
      if (recorded < selectedCheckCount) {
        singleAgentVerification +=
          " Some recorded check outcomes are unavailable.";
      }
      singleAgentVerification += task.lifecycle === "cancelled"
        ? " This run was cancelled; no further checks will run."
        : singleAgentRun.result?.state === "accepted"
        ? " This result was accepted."
        : task.archived
        ? " This task is archived."
        : " This run is complete.";
    } else {
      singleAgentVerification +=
        " Every selected check must pass before you can accept it.";
    }
  }
  // A failed step with a retry prerequisite is the service's own finding that
  // an instruction file still differs, so its review path is offered too.
  const guidanceConflict = !singleAgent && (
    task.progress?.reason_code === "workflow.attempt_readiness_stale" ||
    state.recovery.some((record) =>
      record.attempt_id === attempt?.id &&
      record.state === "attention_required" && (
        typeof record.retry_prerequisite === "string" ||
        (typeof record.detail === "object" && record.detail !== null &&
          "cause" in record.detail && typeof record.detail.cause === "string" &&
          record.detail.cause.includes(
            "worktree policy file changed after verified materialization:",
          ))
      )
    )
  );
  // Follows whichever explanation the panel would otherwise show.
  const setupProblem = !terminal && !singleAgent
    ? projectSetupProblem(
      project,
      task.progress ? task.progress.reason_code : waitingBlocker?.code,
    )
    : undefined;
  const restoreDecision = state.decisions.find((decision) =>
    decision.subject.recovery_id === "database-restore-hold"
  );
  const affectedByRestore = restoreDecision?.prerequisites.some((item) =>
    typeof item.evidence === "object" && item.evidence !== null &&
    "task_id" in item.evidence && item.evidence.task_id === task.id
  );
  const transitionProposals = state.controls.filter((value) =>
    value.attempt_id === attempt?.id && value.kind === "transition_proposal"
  );
  const managerGeneration = task.role_settings.filter((value) =>
    value.role === "manager"
  )
    .sort((left, right) => right.revision - left.revision)
    .find((value) => value.effective_generation_id)?.effective_generation_id;
  const proposals = transitionProposals.filter((value) =>
    !terminal && value.state === "proposed" &&
    !!managerGeneration && value.role_generation_id === managerGeneration &&
    value.payload.role_generation_id === managerGeneration &&
    value.payload.expected_task_version === task.version &&
    value.payload.source_phase === attempt?.phase &&
    (value.payload.plan_hash ?? null) === (attempt?.plan_hash ?? null) &&
    (value.payload.candidate_hash ?? null) === (attempt?.candidate_hash ?? null)
  );
  const historicalProposals = transitionProposals.filter((value) =>
    !proposals.includes(value)
  );
  const passedChecks =
    selectedChecks.filter((selection) =>
      selection.latest_run?.freshness_state === "current" &&
      selection.latest_run.status === "finished" &&
      selection.latest_run.exit_code === 0
    ).length;
  const guidance = state.guidance.filter((item) =>
    item.attempt_id === attempt?.id
  );
  const onTabKey = (event: ReactKeyboardEvent<HTMLButtonElement>) => {
    const index = TABS.findIndex((item) => item.id === tab);
    const next = event.key === "ArrowRight"
      ? (index + 1) % TABS.length
      : event.key === "ArrowLeft"
      ? (index - 1 + TABS.length) % TABS.length
      : event.key === "Home"
      ? 0
      : event.key === "End"
      ? TABS.length - 1
      : -1;
    if (next < 0) return;
    event.preventDefault();
    chooseTab(TABS[next].id);
    const target = document.getElementById(`task-tab-${TABS[next].id}`);
    target?.focus();
    // Focusing alone can leave a tab at the end of the horizontally scrolling
    // strip partly outside it on narrow windows.
    target?.scrollIntoView({ block: "nearest", inline: "nearest" });
  };

  const overview = (
    <div className="task-overview">
      <div className="task-overview-main">
        <ReviewPanel
          task={task}
          lanes={tripLanes.filter((lane) => lane.attempt_id === attempt?.id)}
          verification={selectedChecks}
          actions={continuationActions}
          onChanged={onChanged}
          onOpenPlan={openPlan}
        />
        {(task.progress || waitingReason) && (
          <section
            className="panel next-step"
            aria-labelledby="task-waiting-title"
          >
            <h3 id="task-waiting-title">Why it is waiting</h3>
            {/* A Single agent stage reason is already the header's status. */}
            {!failedProbe && !(singleAgent &&
              (task.progress?.waiting_reason || waitingReason) ===
                status.detail) &&
              (
                <p>
                  {setupProblem || task.progress?.waiting_reason ||
                    waitingReason}
                </p>
              )}
            {setupProblem && (
              <>
                <button
                  className="primary compact"
                  onClick={() => onOpenSetup(task.project_id)}
                >
                  Open project setup
                </button>
                <TechnicalDetails>
                  <p>
                    {task.progress?.waiting_reason || waitingReason}{" "}
                    · project readiness{" "}
                    {project?.trip?.readiness ?? "not reported"}
                  </p>
                </TechnicalDetails>
              </>
            )}
            {task.progress && <ProgressFacts progress={task.progress} />}
          </section>
        )}
        {showInputReport && (
          <section
            className="panel next-step"
            aria-labelledby="task-question-title"
            data-attention-target={questionSession
              ? `session:${questionSession.id}`
              : undefined}
            tabIndex={-1}
          >
            <CurrentInputReport
              content={content}
              error={contentError}
              titleId="task-question-title"
              onRefresh={() => {
                reloadContent();
                onChanged();
              }}
              onOpenReports={() => chooseTab("activity")}
            />
            {attempt?.plan && (
              <div className="question-plan">
                <button
                  type="button"
                  className="plan-open"
                  onClick={() => {
                    const view = currentPlanView(task);
                    if (view) openPlan(view);
                  }}
                >
                  Open the task's current plan
                </button>
                <small className="hint">
                  LLMRelay cannot tell which plan this report refers to, so the
                  task's current plan is offered only as context. Any plan or
                  section the agent means is named in its own words above.
                </small>
              </div>
            )}
            {questionSession
              ? (
                <>
                  <label>
                    Your reply to the manager
                    <textarea
                      value={answer}
                      onChange={(event) => setAnswer(event.target.value)}
                      placeholder="The manager receives this when it next pauses between steps."
                    />
                  </label>
                  <button
                    className="primary compact"
                    disabled={!answer.trim()}
                    onClick={() => void sendAnswer()}
                  >
                    Send reply
                  </button>
                  <p className="hint">
                    {askedBy && currentInput?.role !== "manager" &&
                      `Replies go to the manager, not directly to ${askedBy.toLowerCase()} that asked. `}
                    Sending a reply does not approve anything or continue the
                    work by itself. If the task is still waiting after the
                    manager has your reply, choose Retry in Controls.
                    {!retryOffered &&
                      " Retry is not available right now; Controls shows what the task is waiting on."}
                  </p>
                </>
              )
              : question
              ? (
                <p className="hint">
                  The manager that receives replies is no longer running, so a
                  reply cannot be sent now. Refresh to see the current state, or
                  use an available action in Controls below once you have
                  resolved what was asked.
                </p>
              )
              : singleAgent
              ? (
                <p className="hint">
                  To answer the agent, type your answer as the message for
                  Resume agent in the Single agent run panel below.{" "}
                  {resumeOffered
                    ? "Resume agent is available now."
                    : "Resume agent is not offered for this run right now. Refresh to check its current state."}
                </p>
              )
              : (
                <p className="hint">
                  This wait is not a question the manager can take a reply to.
                  Resolve what is described above, then use an available action
                  in Controls below.
                </p>
              )}
          </section>
        )}
        {planRequestProblem && (
          <p className="warning" role="status">
            {planRequestProblem}{" "}
            <button
              type="button"
              onClick={() => {
                setPlanRequestProblem("");
                onChanged();
              }}
            >
              Refresh
            </button>
          </p>
        )}

        {frozenSource && <p className="hint">Queue task validates the task’s current workflow setup. A setup refusal leaves this draft unchanged. After admission, conversation capacity may delay Ready work until the session is disconnected; releasing capacity can start queued work when pickup is enabled.</p>}
        <WorkflowControls
          task={task}
          project={project}
          execution={state.workflow_execution?.find((item) => item.project_id === task.project_id)}
          controls={state.controls}
          sessions={state.active_sessions}
          switches={state.switches}
          actions={continuationActions}
          decision={workflowDecision}
          onOpenSetup={onOpenSetup}
          onOpenRecoveryRecord={onOpenRecoveryRecord}
          onChanged={onChanged}
        />
        <RecoveryPanel
          task={task}
          records={state.recovery.filter((value) =>
            value.attempt_id === attempt?.id &&
            value.state === "attention_required"
          )}
          sessions={state.active_sessions}
          actions={continuationActions}
          selectedRecordId={selectedRecoveryId}
          onChanged={onChanged}
        />
        <GuidanceRecovery
          task={task}
          allowFreshApproval={guidanceConflict}
          onChanged={onChanged}
        />
        {singleAgent
          ? (
            <section className="panel verification-summary">
              <h3>Verification</h3>
              <p>
                {singleAgentVerification}
              </p>
            </section>
          )
          : (
            <section className="panel verification-summary">
              <h3>Verification</h3>
              <p>
                {selectedChecks.length
                  ? `${passedChecks} of ${selectedChecks.length} selected checks passed on the current result.`
                  : attempt
                  ? "No verification checks are selected yet."
                  : "Checks are selected when the plan is written."}
              </p>
              <button
                className="link-button"
                onClick={() => chooseTab("checks")}
              >
                Open Checks
              </button>
            </section>
          )}
      </div>
      <div className="task-overview-side">
        <section className="panel" aria-labelledby="task-summary-title">
          <h3 id="task-summary-title">Task details</h3>
          <dl className="scope-facts">
            {project && <><dt>Project folder</dt><dd><code>{project.repository_path}</code></dd></>}
            <dt>Workflow</dt><dd>{singleAgent ? "Single agent" : "TRIP · separate planning and review"}</dd>
          </dl>
          {task.description.trim()
            ? (
              <MarkdownContent
                className="task-description"
                text={task.description}
              />
            )
            : <p className="empty">No description.</p>}
          {task.acceptance_criteria.length > 0 && (
            <>
              <h4>Done when</h4>
              <ul className="acceptance-list">
                {task.acceptance_criteria.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            </>
          )}
          <ObservedUsageDetails usage={task.observed_usage} label="Task" />
        </section>
        {task.knowledge && <TaskKnowledgePanel task={task} content={content} onChanged={onChanged} />}
        {guidance.length > 0 && (
          <section className="panel">
            <h4>Your replies</h4>
            <ul className="guidance-history">
              {guidance.map((item) => (
                <li key={String(item.id)}>
                  <span>{String(item.body)}</span>
                  <em>{guidanceState(String(item.state))}</em>
                  {item.state === "queued" && !item.report_reminder &&
                      [
                        "awaiting_supported_idle_boundary",
                        "human_guidance_edited",
                      ].includes(String(item.reason)) &&
                      !item.delivery_session_id && item.unsubmitted === true &&
                      managerGeneration === item.role_generation_id
                    ? (
                      <>
                        <button
                          onClick={() => {
                            setEditGuidance(String(item.id));
                            setEditBody(String(item.body));
                            draftVersion.current += 1;
                          }}
                        >
                          Edit
                        </button>
                        <button
                          onClick={() =>
                            apply({
                              kind: "cancel_guidance",
                              task_id: task.id,
                              guidance_id: item.id,
                              expected_revision: item.message_revision,
                              expected_version: task.version,
                            })}
                        >
                          Cancel
                        </button>
                        {editGuidance === item.id && (
                          <>
                            <textarea
                              value={editBody}
                              onChange={(event) => {
                                setEditBody(event.target.value);
                                draftVersion.current += 1;
                              }}
                            />
                            <button
                              onClick={async () => {
                                const revision = draftVersion.current;
                                if (
                                  await apply({
                                    kind: "edit_guidance",
                                    task_id: task.id,
                                    guidance_id: item.id,
                                    expected_revision: item.message_revision,
                                    expected_version: task.version,
                                    body: editBody,
                                  }) && draftRef.current.task === task.id &&
                                  draftRef.current.edit === editBody &&
                                  draftVersion.current === revision
                                ) setEditGuidance(undefined);
                              }}
                            >
                              Save guidance
                            </button>
                          </>
                        )}
                      </>
                    )
                    : (
                      <small>
                        Only queued, unreserved, unsubmitted guidance for the
                        current manager can be changed.
                      </small>
                    )}
                </li>
              ))}
            </ul>
          </section>
        )}

        {affectedByRestore && (
          <p className="warning">
            This task is on hold after a database restore. See Needs your
            attention for what to do.
          </p>
        )}
        {proposals.map((proposal) => (
          <section className="panel" key={String(proposal.id)}>
            <h3>The manager proposed moving to another step</h3>
            <TechnicalDetails>
              <pre>{JSON.stringify(proposal.payload, null, 2)}</pre>
            </TechnicalDetails>
            {!terminal && (
              <button
                onClick={() =>
                  apply({
                    kind: "apply_transition",
                    task_id: task.id,
                    proposal_id: proposal.id,
                    expected_version: task.version,
                  })}
              >
                Apply proposed step
              </button>
            )}
          </section>
        ))}
      </div>
    </div>
  );

  const changes = (
    <div className="task-tab-stack">
      <WorkSummary task={task} />
      <section className="panel">
        <h3>Depends on</h3>
        <p className="hint">
          {dependenciesEditable
            ? "Add or remove dependencies before this task starts. Removing one lets this task proceed without waiting for those changes."
            : "Dependencies are fixed once a task starts. Restore an archived draft before editing its dependencies."}
        </p>
        {task.dependencies.map((item) => {
          const other = state.tasks.find((value) => value.id === item.task_id);
          const dependencyId = String(item.task_id);
          const integrationRef = integrationRefs[dependencyId] ?? "";
          return (
            <div className="review-row" key={dependencyId}>
              <strong>{other?.title || String(item.task_id)}</strong>
              <span>
                {item.verified_at
                  ? "Its accepted changes are in this task's starting commit."
                  : "Waiting for its accepted changes to be integrated."}
              </span>
              {dependenciesEditable && !item.verified_at && (
                <div className="compact-fields">
                  <label>
                    Integrated commit or branch
                    <input
                      aria-label={`Integration ref for ${dependencyId}`}
                      value={integrationRef}
                      disabled={queueBusy}
                      onChange={(event) => {
                        const value = event.target.value;
                        setIntegrationRefs((refs) => ({ ...refs, [dependencyId]: value }));
                      }}
                      placeholder="Exact integrated git ref"
                    />
                  </label>
                  <button
                    disabled={queueBusy || !integrationRef}
                    onClick={() =>
                      queueMutation({
                        kind: "record_integration",
                        task_id: task.id,
                        depends_on_task_id: item.task_id,
                        git_ref: integrationRef,
                        expected_version: task.version,
                      })}
                  >
                    Record
                  </button>
                </div>
              )}
              {dependenciesEditable && (
                <button
                  disabled={queueBusy}
                  aria-label={`Remove dependency on ${
                    other?.title || String(item.task_id)
                  }`}
                  onClick={() =>
                    queueMutation({
                      kind: "remove_dependency",
                      task_id: task.id,
                      depends_on_task_id: item.task_id,
                      expected_version: task.version,
                    })}
                >
                  Remove dependency
                </button>
              )}
              <TechnicalDetails>
                <p>
                  {String(item.task_id)}
                  {item.verified_at ? ` · ${String(item.integration_ref)}` : ""}
                </p>
              </TechnicalDetails>
            </div>
          );
        })}
        {!task.dependencies.length && (
          <p className="empty">This task does not depend on another task.</p>
        )}
        {dependenciesEditable && (
          <div className="compact-fields">
            <label>
              Add a task this depends on
              <select
                aria-label="Dependency task"
                value={dependency}
                disabled={queueBusy}
                onChange={(event) => setDependency(event.target.value)}
              >
                <option value="">Choose a task in this project</option>
                {state.tasks.filter((value) =>
                  value.id !== task.id &&
                  value.project_id === task.project_id &&
                  !value.archived && value.lifecycle !== "cancelled" &&
                  !task.dependencies.some((item) => item.task_id === value.id)
                ).map((value) => (
                  <option value={value.id} key={value.id}>
                    {value.title}
                  </option>
                ))}
              </select>
            </label>
            <button disabled={queueBusy || !dependency} onClick={addDependency}>
              Add
            </button>
          </div>
        )}
      </section>
    </div>
  );

  const checksTab = singleAgent
    ? (
      <div className="task-tab-stack">
        <section className="panel">
          <h3>Selected checks</h3>
          <p className="hint">
            This Single agent run's checks are listed with the run on Overview,
            where you can review and authorize each exact command. TRIP review
            rounds do not apply to Single agent work.
          </p>
          <button className="link-button" onClick={() => chooseTab("overview")}>
            Open Overview
          </button>
        </section>
      </div>
    )
    : (
      <div className="task-tab-stack">
        <section className="panel">
          <h3>Verification checks</h3>
          <p className="hint">
            The manager selects which of the project's checks apply. Each check
            runs only after you approve it, and only on the exact result it was
            approved for.
          </p>
          {selectedChecks.map((selection) => {
            const check = tripChecks.find((item) =>
              item.id === selection.check_id
            );
            const authorized = selection.authorization.authorized;
            const actionable =
              selection.authorization.action_state !== "inactive";
            const run = selection.latest_run;
            const runLabel = !run
              ? "Not run yet"
              : run.freshness_state !== "current"
              ? "Result is out of date"
              : run.status === "finished"
              ? run.exit_code === 0 ? "Passed on this version" : "Failed on this version"
              : run.status.replaceAll("_", " ");
            return (
              <div
                className="verification-row"
                key={`${selection.check_id}:${selection.selected_revision}`}
              >
                <div>
                  <strong>
                    {check?.original_text || check?.check_key ||
                      "Selected check"}
                  </strong>
                  <small>
                    {check?.category === "focused"
                      ? "Focused check"
                      : check?.category === "broad"
                      ? "Full check"
                      : check?.category || "Check"}
                    {selection.required ? " · required" : ""}
                  </small>
                </div>
                <span
                  className={`badge ${
                    runLabel === "Passed on this version"
                      ? "supported"
                      : runLabel === "Failed on this version"
                      ? "danger"
                      : "waiting"
                  }`}
                >
                  {runLabel}
                </span>
                <TechnicalDetails>
                  <p>
                    {check?.check_key} · selection revision{" "}
                    {selection.selected_revision} · relevant inputs{" "}
                    {check?.relevant_inputs.join(", ") || "none declared"}{" "}
                    · coverage {run?.acceptance_coverage.length || 0}/
                    {check?.acceptance_rows.length || 0} acceptance rows
                    {run ? ` · ${run.status} · ${run.freshness_state}` : ""}
                  </p>
                  {run && Boolean(run.evidence) && (
                    <pre>{JSON.stringify(run.evidence, null, 2)}</pre>
                  )}
                </TechnicalDetails>
                {!terminal && (
                  <>
                    <ServiceCheckPermissionActions
                      selection={selection}
                      onDecision={(decision, lifetime) =>
                        apply({
                          kind: "trip",
                          action: "authorize_check",
                          attempt_id: selection.attempt_id,
                          check_id: selection.check_id,
                          selected_revision: selection.selected_revision,
                          exact_command_hash: selection.exact_command_hash,
                          scope_hash: selection.scope_hash,
                          decision,
                          lifetime,
                        })}
                      onRevoke={(rule_id, expected_revision) =>
                        apply({
                          kind: "trip",
                          action: "revoke_check_permission_rule",
                          rule_id,
                          expected_revision,
                        })}
                    />
                    <div className="button-row">
                      <button
                        disabled={!attempt ||
                          selection.attempt_id !== attempt.id ||
                          !authorized || !actionable}
                        onClick={() => {
                          const body = {
                            kind: "check_run",
                            attempt_id: attempt?.id,
                            check_id: selection.check_id,
                          };
                          const key =
                            `check_run:${body.attempt_id}:${body.check_id}`;
                          void executeTaskRequest(key, body, false, operation);
                        }}
                      >
                        {selection.authorization.action_state ===
                            "current_receipt"
                          ? "Run the approved check again"
                          : "Run the approved check"}
                      </button>
                    </div>
                  </>
                )}
              </div>
            );
          })}
          {!selectedChecks.length && (
            <p className="empty">
              No verification checks are selected. The task cannot be verified
              as complete until the checks that apply have passed.
            </p>
          )}
        </section>
        {checks.length > 0 && (
          <section className="panel">
            <h3>Check runs</h3>
            {checks.map((check) => (
              <article className="review-row" key={String(check.id)}>
                <strong>
                  {tripChecks.find((item) =>
                    item.id === check.check_id
                  )
                    ?.original_text ||
                    String(check.suite_name || check.executable)}
                </strong>
                <span>
                  {check.status === "finished"
                    ? check.exit_code === 0
                      ? "Passed"
                      : `Failed (exit ${String(check.exit_code)})`
                    : String(check.status).replaceAll("_", " ")}
                </span>
                {Boolean(check.evidence) && (
                  <TechnicalDetails>
                    <pre>{JSON.stringify(check.evidence, null, 2)}</pre>
                  </TechnicalDetails>
                )}
              </article>
            ))}
          </section>
        )}
        {historicalSuites.length > 0 && (
          <details className="panel">
            <summary>Older check results</summary>
            {historicalSuites.map((suite) => {
              const runs = checks.filter((check) =>
                check.suite_name === suite.name || check.suite_id === suite.id
              );
              return (
                <article className="review-row" key={String(suite.id)}>
                  <strong>{String(suite.name)}</strong>
                  {runs.length
                    ? runs.map((run) => (
                      <div key={String(run.id)}>
                        <span>{String(run.status)}</span>
                        {Boolean(run.evidence) && (
                          <pre>{JSON.stringify(run.evidence, null, 2)}</pre>
                        )}
                      </div>
                    ))
                    : <span>No recorded result</span>}
                </article>
              );
            })}
          </details>
        )}
        <section className="panel">
          <h3>TRIP reviews</h3>
          {task.review_budgets.filter((budget) =>
            budget.attempt_id === attempt?.id
          ).map((budget) => (
            <article className="review-row" key={budget.id}>
              <strong>
                {budget.kind === "plan"
                  ? "Plan reviews"
                  : budget.kind === "code"
                  ? "Code reviews"
                  : "Final verifications"}
              </strong>
              <span>
                {budget.spent} used · {budget.remaining} left
              </span>
              {!terminal && budget.remaining === 0 && (
                <small className="hint">
                  No reviews of this kind are left. The dashboard cannot add
                  more.
                </small>
              )}
            </article>
          ))}
          {task.reviews.map((review) => (
            <article className="review-row" key={review.id}>
              <strong>
                {review.kind === "plan"
                  ? "Plan review"
                  : review.kind === "code"
                  ? "Code review"
                  : "Final verification"}
              </strong>
              <span>
                {review.verdict
                  ? outcomeLabel(review.verdict)
                  : review.delivery_state === "delivered"
                  ? "In progress"
                  : review.delivery_state.replaceAll("_", " ")}
              </span>
              {review.feedback && <MarkdownContent text={review.feedback} />}
            </article>
          ))}
          {!task.reviews.length && (
            <p className="empty">No reviews have been requested yet.</p>
          )}
        </section>
      </div>
    );

  const activity = (
    <div className="task-tab-stack">
      <section className="panel">
        <h3>Current agent output</h3>
        <SessionTree
          title="Agents for this task"
          empty="No agent has run for this task yet."
          sessions={taskSessions}
          access={access}
          permissionRequests={state.permission_requests}
          taskTitle={() => undefined}
          setupProjectId={() => task.project_id}
          onOpenSetup={onOpenSetup}
          onOpenRoleSettings={openRecoveryRole}
          onOpenControls={(_session, managerChange) => openRecoveryControls(managerChange)}
        />
      </section>
      <section className="panel">
        <h3 id="task-activity-reports">Reports</h3>
        {singleAgentRun?.review && content?.records.filter((record) => record.role === "single_agent_reviewer" && record.outcome === "review_complete" && record.summary === singleAgentRun.review?.summary).map((record) => <section key={record.id} aria-label="Reviewer finding sources"><h4>Reviewer findings · report {record.id}</h4>{singleAgentRun.review!.findings.slice(0, 256).map((finding, index) => <div key={index}><p>{finding}</p><FindingKnowledgeSource projectId={task.project_id} parent={{ kind: "single_agent_review", delivery_id: singleAgentRun.review!.delivery_id, role_result_id: record.id, attempt_id: singleAgentRun.attempt_id }} field="findings" index={index} text={finding} title={`Reviewer finding ${index + 1}`} /></div>)}</section>)}
        <ReportList
          content={content}
          error={contentError}
          projectId={task.project_id}
          taskId={task.id}
          attemptId={attempt?.id}
          started={!!attempt}
        />
      </section>
      {historicalProposals.length > 0 && (
        <details className="panel">
          <summary>Earlier transition proposals</summary>
          <p>These proposals no longer apply to the current task state.</p>
          {historicalProposals.map((proposal) => (
            <article className="review-row" key={proposal.id}>
              <strong>
                {workflowLabel(String(proposal.payload.source_phase))} →{" "}
                {workflowLabel(String(proposal.payload.phase))}
              </strong>
              <TechnicalDetails>
                <pre>{JSON.stringify(proposal.payload, null, 2)}</pre>
              </TechnicalDetails>
            </article>
          ))}
        </details>
      )}
      <section className="panel">
        <h3>Task Activity</h3>
        {[...commandIdentities.current].filter(([key]) =>
          ["edit_guidance:", "cancel_guidance:", "add_task_comment:"].some((
            prefix,
          ) => key.startsWith(prefix))
        ).map(([key, saved]) => (
          <div key={key}>
            <p>
              A saved request needs reconciliation. Check the current task
              before retrying this exact submission.
            </p>
            <TechnicalDetails>
              <pre>{saved.body}</pre>
            </TechnicalDetails>
            <button
              onClick={() =>
                executeTaskRequest(
                  key,
                  JSON.parse(saved.body) as Record<string, unknown>,
                  true,
                  undefined,
                  saved,
                )}
            >
              Retry saved request
            </button>
          </div>
        ))}
        <label>
          Comment<textarea
            value={commentDraft}
            onChange={(event) => {
              setCommentDraft(event.target.value);
              draftVersion.current += 1;
            }}
          />
        </label>
        <button
          disabled={interactionBusy || !commentDraft.trim()}
          onClick={async () => {
            const revision = draftVersion.current;
            if (
              await apply({
                kind: "add_task_comment",
                task_id: task.id,
                body: commentDraft,
              })
            ) {
              if (
                draftRef.current.task === task.id &&
                draftRef.current.comment === commentDraft &&
                draftVersion.current === revision
              ) setCommentDraft("");
              void refreshActivity();
            }
          }}
        >
          Add comment
        </button>
        <p>
          Comments stay on this task. They do not send instructions to agents
          or approve work.
        </p>
        {activityError && <ErrorNotice error={activityError} />}
        <ActivityTimeline
          tasks={state.tasks}
          events={activityPage?.events || []}
          limit={activityPage?.events.length || 40}
          references={Object.fromEntries([
            ...(content?.records || []).filter((record) =>
              record.kind === "report"
            ).map((record) =>
              [`role_result:${record.id}`, {
                label: "Open recorded report",
                open: () =>
                  document.getElementById("task-activity-reports")
                    ?.scrollIntoView({ block: "start" }),
              }] as const
            ),
            ...checks.map((check) =>
              [`check_run:${check.id}`, {
                label: "Open checks",
                open: () => chooseTab(singleAgent ? "overview" : "checks"),
              }] as const
            ),
            ...(singleAgent ? [] : task.reviews).map((review) =>
              [`review_request:${review.id}`, {
                label: "Open reviews",
                open: () => chooseTab("checks"),
              }] as const
            ),
          ])}
        />
        {activityPage?.historical_associations_incomplete && (
          <p>Older events with no recorded task association are unavailable.</p>
        )}
        {activityPage?.next_cursor && (
          <button onClick={loadOlderActivity}>Load older</button>
        )}
      </section>
      {task.recipe_provenance && (
        <section className="panel">
          <h3>Created from a TRIP recipe</h3>
          <p>
            {task.recipe_provenance.recipe_name} · recipe revision{" "}
            {task.recipe_provenance.recipe_revision}
          </p>
          {task.recipe_provenance.schedule_id && (
            <p>
              Created by a schedule for{" "}
              {localTime(task.recipe_provenance.scheduled_for_utc)}.
            </p>
          )}
          <p className="hint">
            If the recipe's settings are out of date, save a current profile set
            and recipe, archive this draft, then create a fresh draft. Restore
            keeps the original settings.
          </p>
          <TechnicalDetails>
            <p>
              Exact recipe revision {task.recipe_provenance.recipe_revision_id}
              {" "}
              · {task.recipe_provenance.family === "single_agent" ? `${(task.recipe_provenance.preset ?? "single_agent").replaceAll("_", " ")} · primary ${task.recipe_provenance.primary_profile_revision_id}${task.recipe_provenance.reviewer_profile_revision_id ? ` · reviewer ${task.recipe_provenance.reviewer_profile_revision_id}` : ""}` : `profile revision ${task.recipe_provenance.profile_revision_id}`}
              {task.recipe_provenance.schedule_id
                ? ` · schedule ${task.recipe_provenance.schedule_id} at ${localTime(task.recipe_provenance.scheduled_for_utc)}`
                : ""}
            </p>
          </TechnicalDetails>
        </section>
      )}
      {!task.archived && (
        <section className="panel">
          <h3>Archive</h3>
          <p className="hint">
            {task.can_archive
              ? "Archiving hides this task. You can restore it from History later."
              : "Only completed tasks and drafts that never started can be archived."}
          </p>
          <button
            disabled={!task.can_archive}
            onClick={() =>
              apply({
                kind: "archive",
                task_id: task.id,
                expected_version: task.version,
              })}
          >
            Archive
          </button>
        </section>
      )}
      {Object.keys(task.legacy || {}).length > 0 && (
        <details className="panel">
          <summary>Preserved legacy record</summary>
          <p>
            <strong>Source:</strong> {String(task.legacy.source || "")}
          </p>
          <p>
            <strong>Hash:</strong>{" "}
            <code>{String(task.legacy.source_hash || "")}</code>
          </p>
          <h4>Validation runs</h4>
          <pre>{JSON.stringify(task.legacy.validation_runs || [], null, 2)}</pre>
          <h4>Validation bugs</h4>
          <pre>{JSON.stringify(task.legacy.validation_bugs || [], null, 2)}</pre>
          <h4>Sections and unknown fields</h4>
          <pre>{JSON.stringify({ frontmatter: task.legacy.frontmatter, unknown_frontmatter: task.legacy.unknown_frontmatter, sections: task.legacy.sections }, null, 2)}</pre>
          <h4>Original source</h4>
          <pre>{String(task.legacy.source_text || "")}</pre>
        </details>
      )}
    </div>
  );

  const roles = (
    <div className="task-tab-stack">
      <RoleSettings
        task={task}
        project={project}
        sessions={state.active_sessions}
        switches={state.switches}
        lanes={tripLanes}
        productionRestrictions={state.production_role_restrictions}
        capabilities={state.capabilities}
        runtimeAdmissions={(state.trip_setups || []).filter((setup) =>
          setup.project_id === task.project_id
        )
          .flatMap((setup) => setup.runtime_admissions)}
        actions={continuationActions}
        execution={state.workflow_execution?.find((item) =>
          item.project_id === task.project_id
        )}
        tasks={state.tasks}
        onChanged={onChanged}
        onOpenManagerControls={() => openRecoveryControls(true)}
      />
      {!singleAgent && (
        <details className="panel">
          <summary>Explorer and implementation lanes</summary>
          {tripExplorer.filter((item) => item.attempt_id === attempt?.id).map((
            decision,
          ) => (
            <article className="review-row" key={decision.id}>
              <strong>
                Explorer · {decision.stage === "planning"
                  ? "planning"
                  : decision.stage === "rescue"
                  ? "extra call"
                  : "final check"}
              </strong>
              <span>
                {decision.activated
                  ? decision.outcome ? "Findings recorded" : "Findings pending"
                  : "Not used"}
              </span>
              <small>
                Explorer findings inform the manager; they never approve a plan,
                change, review or result.
              </small>
              {typeof decision.outcome?.summary === "string" && <FindingKnowledgeSource projectId={task.project_id} parent={{ kind: "explorer", decision_id: decision.id, attempt_id: decision.attempt_id }} field="summary" index={null} text={decision.outcome.summary} title="Explorer summary" />}
              {Array.isArray(decision.outcome?.evidence) && decision.outcome.evidence.slice(0, 256).map((value: unknown, index: number) => knowledgeFindingText(value) !== undefined ? <div key={index}><pre>{knowledgeFindingText(value)}</pre><FindingKnowledgeSource projectId={task.project_id} parent={{ kind: "explorer", decision_id: decision.id, attempt_id: decision.attempt_id }} field="evidence" index={index} text={knowledgeFindingText(value)!} title={`Explorer evidence ${index + 1}`} /></div> : null)}
              {decision.outcome && <SaveKnowledgeSource projectId={task.project_id} source={{ kind: "historical", source: { task_id: task.id, attempt_id: decision.attempt_id, kind: "explorer_decision", id: decision.id } }} title="Explorer decision metadata" />}
              <TechnicalDetails>
                <pre>
                {JSON.stringify(
                  { trigger: decision.trigger, limits: decision.limits, census: decision.census },
                  null,
                  2,
                )}
                </pre>
              </TechnicalDetails>
            </article>
          ))}
          {tripLanes.filter((item) => item.attempt_id === attempt?.id).map((
            lane,
          ) => (
            <article className="review-row" key={lane.id}>
              <strong>Lane {lane.lane_key} · {lane.state}</strong>
              <span>Owns {lane.owned_paths.join(", ")}</span>
              <TechnicalDetails>
                <p>
                  Shared: {lane.shared_paths.join(", ") || "none"} · protected:
                  {" "}
                  {lane.protected_paths.join(", ") || "none"} · dependencies:
                  {" "}
                  {lane.dependencies.join(", ") || "none"}{" "}
                  · effective generation{" "}
                  {lane.effective_generation_id || "pending"}
                </p>
              </TechnicalDetails>
            </article>
          ))}
          {!tripLanes.some((item) => item.attempt_id === attempt?.id) && (
            <p className="hint">
              The implementer works in a single lane unless the plan splits the
              work.
            </p>
          )}
        </details>
      )}
    </div>
  );

  return (
    <div className="task-dialog-backdrop">
      <section
        ref={dialog}
        inert={planView !== undefined}
        className="task-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="task-dialog-title"
        aria-describedby="task-dialog-status"
        data-attention-target={`task:${task.id}`}
        tabIndex={-1}
        onKeyDown={trapTab}
      >
        <header className="task-dialog-header">
          <div className="task-dialog-topline">
            <span className="eyebrow">{project?.display_name || "Task"}</span>
            <button
              ref={closeButton}
              className="icon-button task-dialog-close"
              aria-label="Close task details"
              onClick={onClose}
            >
              <span aria-hidden="true">×</span>
            </button>
          </div>
          <div className="task-dialog-title-row">
            <h2 id="task-dialog-title">{task.title}</h2>
            <StatusBadge
              status={failedProbe
                ? { ...status, label: "Profile probe failed" }
                : status}
            />
          </div>
          <p className="task-dialog-status" id="task-dialog-status">
            {failedProbe
              ? "This probe did not establish the evidence needed to admit the profile. Review the recovery steps in the Single agent run panel."
              : status.detail}
          </p>
          {nextAction && onTaskAction && (
            <div className="task-dialog-next">
              <button
                className="primary"
                onClick={() => onTaskAction(nextAction)}
              >
                {nextAction.action.label}
              </button>
              {nextAction.item_ids.length > 1 && (
                <details className="task-dialog-more">
                  <summary>
                    {nextAction.item_ids.length} items need you for this task
                  </summary>
                  <ul>
                    {nextAction.item_ids.slice(1).map((itemId) => {
                      const item = state.attention.find((candidate) =>
                        candidate.id === itemId
                      );
                      if (!item) return null;
                      return (
                        <li key={itemId}>
                          <span>{item.title}</span>
                          <button
                            type="button"
                            onClick={() => onTaskAction(nextAction, itemId)}
                          >
                            {item.action?.label || "Open"}
                            <span className="visually-hidden">
                              : {item.title}
                            </span>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </details>
              )}
            </div>
          )}
          {headerPermission && onOpenPermission && (
            <div className="task-dialog-permission" role="status">
              <span>
                <strong>Waiting for your approval:</strong>{" "}
                {roleLabel(headerPermission.role)} wants to use{" "}
                {headerPermission.tool_name}
                {waitingPermissions.length > 1 &&
                  ` · ${waitingPermissions.length} requests waiting`}
              </span>
              <button
                className="task-permission-action"
                onClick={() =>
                  onOpenPermission(headerPermission)}
              >
                Review approval request
              </button>
            </div>
          )}
          <PhaseProgress task={task} />
          <div className="task-tabs" role="tablist" aria-label="Task sections">
            {TABS.map((item) => (
              <button
                key={item.id}
                id={`task-tab-${item.id}`}
                role="tab"
                aria-selected={tab === item.id}
                aria-controls="task-tab-panel"
                tabIndex={tab === item.id ? 0 : -1}
                className={tab === item.id ? "active" : ""}
                onClick={() => chooseTab(item.id)}
                onKeyDown={onTabKey}
              >
                {item.label}
              </button>
            ))}
          </div>
        </header>
        <div
          className="task-dialog-body"
          id="task-tab-panel"
          role="tabpanel"
          aria-labelledby={`task-tab-${tab}`}
        >
          {tab === "overview" && <>{overview}
            <section className="panel" aria-label="Saved conversation sources">
              <h3>Conversation source</h3>
              {sourcesError ? <><ErrorNotice error={sourcesError} /><button onClick={() => setSourcesRetry((value) => value + 1)}>Retry saved sources</button></> : !currentSources ? <p role="status">Loading saved conversation sources…</p> : !frozenSource ? <p>No saved conversation source is linked to this task.</p> : <>
                <p>Frozen reference material saved with this task. Later conversation activity and task edits do not change these excerpts.</p>
                <button disabled={!onOpenConversation} onClick={() => onOpenConversation?.(task.project_id, frozenSource.bundle.conversation_id)}>Open exact source conversation</button>
                <p>{frozenSource.bundle.attribution.model} · {frozenSource.bundle.attribution.effort} · {frozenSource.bundle.history_coverage}</p>
                {!frozenSource.bundle.messages.length && <p>No source messages selected; the source conversation link is saved.</p>}
                {frozenSource.bundle.messages.map((message) => <article key={message.id}><strong>{message.source.kind === "user" ? "You" : "Assistant"}</strong><p className="conversation-excerpt">{message.text}</p><small>{message.coverage} · sequence {message.first_sequence}–{message.last_sequence}</small><details><summary>Saved message details</summary><pre>{JSON.stringify({ id: message.id, source: message.source, content_hash: message.content_hash }, null, 2)}</pre></details></article>)}
                <details><summary>Frozen profile, adapter and coverage metadata</summary><pre>{JSON.stringify({ project_id: frozenSource.bundle.project_id, conversation_id: frozenSource.bundle.conversation_id, format_revision: frozenSource.bundle.format_revision, through_sequence: frozenSource.bundle.through_sequence, history_coverage: frozenSource.bundle.history_coverage, attribution: frozenSource.bundle.attribution, bundle_hash: frozenSource.bundle_hash }, null, 2)}</pre></details>
              </>}
            </section>
          </>}
          {tab === "changes" && changes}
          {tab === "checks" && checksTab}
          {tab === "roles" && roles}
          {tab === "activity" && activity}
          {queueBusy && (
            <p role="status">
              Updating this task.{" "}
              <button onClick={onChanged}>Refresh task</button>
            </p>
          )}
          {deleteVersion === task.version && task.draft_deletion?.allowed && (
            <section className="panel" aria-label="Confirm draft deletion">
              <h3>Delete “{task.title}”?</h3>
              <p>
                This permanently removes the unused draft and its settings. It
                cannot be restored.
              </p>
              <button
                disabled={queueBusy}
                onClick={() => setDeleteVersion(null)}
              >
                Keep draft
              </button>
              <button
                className="danger"
                disabled={queueBusy}
                onClick={() =>
                  queueMutation({
                    kind: "delete_draft_task",
                    task_id: task.id,
                    expected_version: task.version,
                  })}
              >
                Confirm delete draft
              </button>
            </section>
          )}
          {error && <ErrorNotice error={error} />}
          <TechnicalDetails>
            <dl className="technical-list">
              <div>
                <dt>Task</dt>
                <dd>{task.id} · version {task.version}</dd>
              </div>
              <div>
                <dt>State</dt>
                <dd>
                  {task.lifecycle} · attention {workflowLabel(task.attention)}
                  {attempt
                    ? ` · phase ${workflowLabel(attempt.phase)} · ${attempt.status}`
                    : ""}
                </dd>
              </div>
              {attempt && (
                <div>
                  <dt>Attempt</dt>
                  <dd>{attempt.id}</dd>
                </div>
              )}
            </dl>
            {taskDecisions.map((decision, index) => (
              <div
                className="decision-explanation"
                key={`${decision.reason_code}:${index}`}
              >
                <strong>
                  {decision.disposition.replaceAll("_", " ")} ·{" "}
                  {workflowLabel(decision.reason_code)}
                </strong>
                <small>
                  Owner {ownerLabel(decision.ownership.owner)} ·{" "}
                  {workflowLabel(decision.ownership.state).replaceAll("_", " ")}
                </small>
                {decision.prerequisites.map((item, itemIndex) => (
                  <small key={`${item.code}:${itemIndex}`}>
                    {item.state}: {item.message || workflowLabel(item.code)}
                  </small>
                ))}
                {decision.next_action && (
                  <small>
                    Next action {workflowLabel(decision.next_action.operation)}
                    {decision.next_action.enabled
                      ? " (available after current revalidation)"
                      : " (unavailable)"}
                  </small>
                )}
              </div>
            ))}
          </TechnicalDetails>
        </div>
        <footer className="task-dialog-footer">
          {task.lifecycle === "backlog" && task.draft_deletion && (
            <div>
              <button
                className="danger"
                disabled={queueBusy || !task.draft_deletion.allowed}
                aria-describedby={task.draft_deletion.reason
                  ? "draft-delete-reason"
                  : undefined}
                onClick={() => setDeleteVersion(task.version)}
              >
                Delete draft
              </button>
              {task.draft_deletion.reason && (
                <p id="draft-delete-reason" className="hint">
                  {task.draft_deletion.reason}
                </p>
              )}
              {dependentTasks.length > 0 && (
                <p className="hint">
                  Used by:{" "}
                  {dependentTasks.map((other) => other.title).join(", ")}
                </p>
              )}
            </div>
          )}
          {liveSession && tab !== "activity" && (
            <button onClick={() => chooseTab("activity")}>
              View agent output
            </button>
          )}
          <span className="hint">No automatic approvals</span>
        </footer>
      </section>
      {planView && (
        <PlanViewer
          view={planView}
          task={task}
          actions={continuationActions}
          returnFocus={planOpener}
          fallbackFocus={closeButton}
          onReopen={setPlanView}
          onClose={() => setPlanView(undefined)}
        />
      )}
    </div>
  );
}
