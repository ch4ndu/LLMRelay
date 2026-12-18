import { providerLabel } from "./types";
import { readPreference, savePreference } from "./storagePreferences";
import { withStorageLock } from "./storageCoordination";
import { ErrorNotice } from "./components/ErrorNotice";
import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  bootstrap,
  desktopTarget,
  pendingDesktopActivation,
  clearDesktopActivation,
  command,
  discardUnknownCmuxSurface,
  operationId,
  setCmuxKeyboardControl,
  viewCmuxSurface,
} from "./api";
import {
  type LiveStateController,
  type LiveStatus,
  startLiveState,
} from "./liveState";
import {
  type AppState,
  type ConversationPromotion,
  type AttentionItem,
  type AttentionTarget,
  type CmuxKeyboardControlAction,
  type CmuxSessionSurface,
  type PermissionRequest,
  type Project,
  roleLabel,
  type Task,
  type TaskAction,
  type TripSetupState,
  type ValidationProvider,
} from "./types";
import {
  nativePromptLabel,
  nativeTurnFailureLabel,
} from "./components/SessionTree";
import {
  attentionFocusElement,
  type AttentionIntent,
  attentionTargetProblem,
  type AttemptTarget,
} from "./components/AttentionInbox";
import { ProjectPicker } from "./components/ProjectPicker";
import { ProjectSettings } from "./components/ProjectSettings";
import { TaskBoard } from "./components/TaskBoard";
import { TaskForm } from "./components/TaskForm";
import { TaskDetail, type TaskTab } from "./components/TaskDetail";
import { pendingApprovalCount } from "./components/ApprovalInbox";
import { Workspace } from "./components/Workspace";
import { History } from "./components/History";
import { Knowledge } from "./components/Knowledge";
import { Recipes } from "./components/Recipes";
import { ConversationWorkspace } from "./components/ConversationWorkspace";
import { DiagnosticsPanel } from "./components/DiagnosticsPanel";
import { CompatibilityDetails, RoleSettings } from "./components/RoleSettings";
import { ProviderSettings } from "./components/ProviderSettings";
type Page =
  | "workspace"
  | "conversations"
  | "board"
  | "recipes"
  | "roles"
  | "providers"
  | "knowledge"
  | "history"
  | "diagnostics";
const pages: Array<{ id: Page; label: string; icon: string; group?: string }> = [
  { id: "workspace", label: "Workspace", group: "Work", icon: "◫" },
  { id: "board", label: "Tasks", icon: "▦" },
  { id: "conversations", label: "Conversations", icon: "◌" },
  { id: "roles", label: "Projects", group: "Project tools", icon: "▣" },
  { id: "recipes", label: "Task templates", icon: "▤" },
  { id: "providers", label: "Providers", icon: "◇" },
  { id: "knowledge", label: "Project notes", icon: "▧" },
  { id: "history", label: "History", group: "Service", icon: "◴" },
  { id: "diagnostics", label: "Service details", icon: "⚙" },
];
const isPage = (value: unknown): value is Page =>
  pages.some((item) => item.id === value);

const knownProviderModels = (state: AppState) => {
  const models: Record<ValidationProvider, string[]> = { codex: [], claude: [] };
  for (const execution of state.workflow_execution ?? []) {
    for (const { current_revision: revision } of execution.profiles) {
      if (revision && revision.provider !== "agy") models[revision.provider].push(revision.model);
    }
  }
  for (const proof of state.provider_validation?.proofs ?? []) {
    models[proof.provider].push(proof.model);
  }
  return models;
};

const TASK_OPERATIONS_PREFIX = "llmrelay.task.operations.";
/**
 * Settles stored draft deletions against a complete snapshot, which lists
 * every task: a task that is gone was deleted, and one at a strictly newer
 * version can no longer be deleted by the older request. A task at or below
 * the requested version (for example after a restored database) proves
 * nothing, and an unreadable request is never settled; both stay stored for
 * an exact replay. Other stored requests are kept untouched.
 */
async function settleDraftDeletions(state: AppState, signal: AbortSignal) {
  const storageKeys: string[] = [];
  for (let index = localStorage.length - 1; index >= 0; index -= 1) {
    const storageKey = localStorage.key(index);
    if (storageKey?.startsWith(TASK_OPERATIONS_PREFIX)) storageKeys.push(storageKey);
  }
  for (const storageKey of storageKeys) {
    if (signal.aborted) return;
    try {
      await withStorageLock(storageKey, () => {
        const entries: unknown = JSON.parse(localStorage.getItem(storageKey) || "[]");
        if (!Array.isArray(entries)) return;
        for (const entry of entries) {
          if (!Array.isArray(entry) || entry.length !== 2 ||
            typeof entry[0] !== "string") return;
          const identity: unknown = entry[1];
          if (!identity || typeof identity !== "object" ||
            !("id" in identity) || typeof identity.id !== "string" ||
            !("body" in identity) || typeof identity.body !== "string") return;
          const body: unknown = JSON.parse(identity.body);
          if (!body || typeof body !== "object" || Array.isArray(body)) return;
        }
        const taskId = storageKey.slice(TASK_OPERATIONS_PREFIX.length);
        const task = state.tasks.find((item) => item.id === taskId);
        const deletePrefix = `delete_draft_task:${taskId}:`;
        const kept = entries.filter((entry: unknown) => {
          if (!Array.isArray(entry) || typeof entry[0] !== "string") return true;
          const key: string = entry[0];
          if (!key.startsWith(deletePrefix)) return true;
          const versionText = key.slice(deletePrefix.length).split(":")[0];
          const version = Number(versionText);
          if (!/^(0|[1-9][0-9]*)$/.test(versionText) || !Number.isSafeInteger(version)) {
            return true;
          }
          return task !== undefined && task.version <= version;
        });
        if (kept.length === entries.length) return;
        if (kept.length) localStorage.setItem(storageKey, JSON.stringify(kept));
        else localStorage.removeItem(storageKey);
      }, signal);
    } catch {
      // Failed cleanup retains the journal for exact replay; never write without its lock.
    }
  }
}
export type Appearance = "system" | "light" | "dark";
const appearanceKey = "llmrelay.appearance";
const isAppearance = (value: unknown): value is Appearance =>
  value === "system" || value === "light" || value === "dark";

export function storedAppearance(): Appearance {
  try {
    const value = localStorage.getItem(appearanceKey);
    return isAppearance(value) ? value : "system";
  } catch {
    return "system";
  }
}

const systemPrefersDark = () =>
  typeof window.matchMedia === "function" &&
  window.matchMedia("(prefers-color-scheme: dark)").matches;

export function applyAppearance(appearance: Appearance): void {
  document.documentElement.dataset.theme = appearance === "dark" ||
      (appearance === "system" && systemPrefersDark())
    ? "dark"
    : "light";
}

type BrowserAlerts = "unavailable" | "off" | "on" | "blocked" | "failed";
const browserAlertHints: Record<BrowserAlerts, string> = {
  unavailable:
    "This browser cannot show notifications here, so waiting items appear only at the top of the page.",
  off:
    "Waiting items always appear at the top of the page. Browser notifications are optional.",
  on:
    "Browser notifications are on for new waits while LLMRelay is in the background, until this page is reloaded. A notification never approves or runs anything.",
  blocked:
    "Browser notifications are blocked for this site, so waiting items appear only at the top of the page.",
  failed:
    "This browser could not show a notification, so waiting items appear only at the top of the page.",
};
const notificationApi = () =>
  "Notification" in window ? window.Notification : undefined;
const browserAlertsFor = (permission: NotificationPermission): BrowserAlerts =>
  permission === "granted" ? "on" : permission === "denied" ? "blocked" : "off";
const pageFocused = () =>
  document.visibilityState === "visible" && document.hasFocus();

/** Something that needs you now, keyed by its exact request or hook event. */
interface WaitNotice {
  key: string;
  title: string;
  detail: string;
  action: string;
  target: AttentionTarget;
}
const permissionWait = (
  state: AppState,
  request: PermissionRequest,
): WaitNotice => ({
  key: `permission:${request.id}`,
  title: `${roleLabel(request.role)} is waiting for your approval`,
  detail: `${
    state.tasks.find((task) => task.id === request.task_id)?.title || "A task"
  } · wants to use ${request.tool_name}`,
  action: "Review approval request",
  target: {
    kind: "permission_request",
    project_id: request.project_id,
    task_id: request.task_id,
    attempt_id: request.attempt_id,
    session_id: request.session_id,
    request_id: request.id,
    request_revision: request.revision,
  },
});
function currentWaits(state: AppState): WaitNotice[] {
  const permissions = state.permission_requests
    .filter((request) => request.actionable)
    .map((request) => permissionWait(state, request));
  const sessions = state.active_sessions
    .filter((session) => !["exited", "launch_failed"].includes(session.status))
    .flatMap((session) => {
      const task = state.tasks.find((item) => item.id === session.task_id);
      const owner = task?.title || "Project setup";
      const target: AttentionTarget = {
        kind: "session",
        project_id: task?.project_id ||
          state.trip_setups?.find((setup) =>
            setup.setup_operation_id === session.setup_operation_id
          )?.project_id || "",
        task_id: session.task_id,
        attempt_id: session.attempt_id,
        session_id: session.id,
        role_generation_id: session.role_generation_id,
      };
      const waits: WaitNotice[] = [];
      const failure = session.native_turn?.failure;
      if (failure) {
        waits.push({
          key: `turn_failure:${session.id}:${failure.hook_event_id}`,
          title: `${roleLabel(session.role)}'s latest turn stopped: ${
            nativeTurnFailureLabel[failure.kind]
          }`,
          detail:
            `${owner} · The session is still open. LLMRelay does not retry or switch models in response to this notice.`,
          action: "Open agent output",
          target,
        });
      }
      const awaitingApproval = state.permission_requests.some((request) =>
        request.actionable && request.session_id === session.id
      );
      if (session.native_prompt && !session.native_prompt.dismissed &&
        (!awaitingApproval || session.native_prompt.kind !== "permission_prompt")) {
        waits.push({
          key: `native_prompt:${session.id}:${session.native_prompt.hook_event_id}`,
          title: `${roleLabel(session.role)} is ${
            nativePromptLabel[session.native_prompt.kind]
          }`,
          detail:
            `${owner} · LLMRelay cannot answer it; open the agent's output to answer it there.`,
          action: "Open agent output",
          target,
        });
      }
      return waits;
    });
  return [...permissions, ...sessions];
}

const stateLabel = (value: string) => {
  const words = value.replaceAll("_", " ");
  return words[0].toUpperCase() + words.slice(1);
};
const resolveProjectSetup = (
  project: Project,
  setups: TripSetupState[],
): { setup?: TripSetupState; warning?: string } => {
  const candidates = setups.filter((setup) => setup.project_id === project.id);
  const expectedId = project.trip?.setup_operation_id;
  if (expectedId) {
    const setup = candidates.find((item) =>
      item.setup_operation_id === expectedId
    );
    return setup ? { setup } : {
      warning:
        `Current setup operation ${expectedId} is missing from this state snapshot. Historical setup rows were not substituted.`,
    };
  }
  const eligibleFallbacks = candidates.filter((item) =>
    !["aborted", "superseded"].includes(item.state)
  );
  if (eligibleFallbacks.length === 1) return { setup: eligibleFallbacks[0] };
  return candidates.length > 0
    ? {
      warning:
        "The project state does not identify one current setup operation. Historical or ambiguous setup rows were left unselected.",
    }
    : {};
};
const empty: AppState = {
  schema: 8,
  generated_at: "",
  incarnation: "",
  revision: "",
  projects: [],
  tasks: [],
  profile_sets: [],
  task_recipes: [],
  recipe_schedules: [],
  production_role_restrictions: [],
  capabilities: [],
  active_sessions: [],
  controls: [],
  guidance: [],
  check_suites: [],
  checks: [],
  switches: [],
  recovery: [],
  history: [],
  instance_settings: {
    version: 1,
    auto_resume_eligible: false,
    updated_at: "",
  },
  restart_candidates: [],
  permission_requests: [],
  permission_rules: [],
  trip_setups: [],
  trip_explorer: [],
  trip_lanes: [],
  trip_checks: [],
  trip_task_verification: [],
  continuation_actions: [],
  decisions: [],
  attention: [],
  resources: {
    active_sessions: 0,
    active_controls: 0,
    queued_guidance: 0,
    running_checks: 0,
    observed_at: "",
    processes: [],
  },
};
export function App() {
  const [state, setState] = useState<AppState>(empty);
  const [page, setPage] = useState<Page>(() => {
    const saved = readPreference("agenticjira.page");
    return isPage(saved) ? saved : "workspace";
  });
  const [project, setProject] = useState<string | undefined>(() =>
    readPreference("agenticjira.project") || undefined
  );
  const taskOpener = useRef<HTMLElement | null>(null);
  const [selectedId, setSelectedId] = useState<string | undefined>(() =>
    readPreference("agenticjira.task") || undefined
  );
  const [form, setForm] = useState<"new" | "edit">();
  const [editing, setEditing] = useState<Task>();
  const [loading, setLoading] = useState(true);
  const [connection, setConnection] = useState<LiveStatus>({
    online: false,
    error: "",
    refreshing: false,
  });
  const [error, setError] = useState("");
  const [lastSuccessfulAt, setLastSuccessfulAt] = useState("");
  const [promotion, setPromotion] = useState<ConversationPromotion>();
  const [sourceConversation, setSourceConversation] = useState<{ project_id: string; conversation_id: string }>();
  const [createdTaskId, setCreatedTaskId] = useState<{ id: string; project_id?: string; after: number }>();
  const [attentionFocus, setAttentionFocus] = useState<AttentionTarget>();
  const [navigationNotice, setNavigationNotice] = useState("");
  const [addingProject, setAddingProject] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const [appearance, setAppearance] = useState<Appearance>(storedAppearance);
  const [browserAlerts, setBrowserAlerts] = useState<BrowserAlerts>(() => {
    const api = notificationApi();
    // Origin permission granted earlier is not this page's opt-in; only Enable turns alerts on.
    if (!api) return "unavailable";
    return api.permission === "denied" ? "blocked" : "off";
  });
  // Wait keys already listed per service incarnation; only later ones alert.
  const announcedWaits = useRef<
    { incarnation: string; keys: Set<string> } | undefined
  >(undefined);
  const openWaitRef = useRef<(wait: WaitNotice) => void>(() => {});
  // Each task keeps the tab it was last shown with while the app is open.
  const [taskTabs, setTaskTabs] = useState<Record<string, TaskTab>>({});
  const pendingSection = useRef<string | undefined>(undefined);
  const pendingFocus = useRef<
    { title: string; target: AttentionTarget; openPlan: boolean } | undefined
  >(undefined);
  // A fresh object per Open plan click, so a repeated click opens it again.
  const [planRequest, setPlanRequest] = useState<AttemptTarget>();
  const live = useRef<LiveStateController | undefined>(undefined);
  const acceptedSnapshots = useRef(0);
  const [hasAcceptedSnapshot, setHasAcceptedSnapshot] = useState(false);
  const [desktopRetry, setDesktopRetry] = useState(0);
  const currentProject = useRef(project);
  currentProject.current = project;
  const currentPage = useRef(page);
  currentPage.current = page;
  const refresh = useCallback(async () => {
    const controller = live.current;
    const before = acceptedSnapshots.current;
    await controller?.refresh();
    if (
      controller && live.current === controller &&
      acceptedSnapshots.current > before
    ) {
      setDesktopRetry((value) => value + 1);
    }
  }, []);
  const viewCmuxSession = useCallback(async (sessionId: string) => {
    const result = await viewCmuxSurface(sessionId, operationId());
    await refresh();
    return result;
  }, [refresh]);
  const setCmuxSessionKeyboardControl = useCallback(async (
    sessionId: string,
    surface: CmuxSessionSurface,
    action: CmuxKeyboardControlAction,
  ) => {
    const result = await setCmuxKeyboardControl(
      sessionId,
      surface.id,
      surface.binding_revision,
      surface.control_revision,
      action,
      operationId(),
    );
    await refresh();
    return result;
  }, [refresh]);
  const discardCmuxSessionSurface = useCallback(async (
    sessionId: string,
    surfaceRouteId: string,
    id: string,
  ) => {
    const result = await discardUnknownCmuxSurface(
      sessionId,
      surfaceRouteId,
      id,
    );
    await refresh();
    return result;
  }, [refresh]);
  useEffect(() => {
    let unmounted = false;
    let controller: LiveStateController | undefined;
    const report = (cause: unknown) =>
      setError(cause instanceof Error ? cause.message : String(cause));
    void bootstrap().catch(report).finally(() => {
      if (unmounted) return;
      try {
        controller = startLiveState({
          onState: (next) => {
            acceptedSnapshots.current += 1;
            setHasAcceptedSnapshot(true);
            setState(next);
            setLastSuccessfulAt(next.generated_at || new Date().toISOString());
            setError("");
            setLoading(false);
          },
          onStatus: (status) => {
            setConnection(status);
            if (status.error) setLoading(false);
          },
        });
        live.current = controller;
      } catch (cause) {
        report(cause);
        setLoading(false);
      }
    });
    return () => {
      unmounted = true;
      controller?.dispose();
      live.current = undefined;
    };
  }, []);
  useEffect(() => {
    const refreshVisible = () => {
      if (document.visibilityState === "visible") void refresh();
    };
    const refreshOnReturn = () => void refresh();
    document.addEventListener("visibilitychange", refreshVisible);
    window.addEventListener("focus", refreshOnReturn);
    window.addEventListener("online", refreshOnReturn);
    return () => {
      document.removeEventListener("visibilitychange", refreshVisible);
      window.removeEventListener("focus", refreshOnReturn);
      window.removeEventListener("online", refreshOnReturn);
    };
  }, [refresh]);
  useEffect(() => {
    if (!createdTaskId || acceptedSnapshots.current <= createdTaskId.after) return;
    const created = state.tasks.find((task) => task.id === createdTaskId.id && (!createdTaskId.project_id || task.project_id === createdTaskId.project_id));
    if (!created) return;
    setProject(created.project_id);
    setSelectedId(created.id);
    setAttentionFocus(undefined);
    setPage("board");
    setCreatedTaskId(undefined);
  }, [createdTaskId, state.tasks, state.revision]);
  // A routed attention click settles in the render that routed it. Without its
  // exact marker nothing stands in: the route is withdrawn, explained and
  // refreshed once.
  useEffect(() => {
    const pending = pendingFocus.current;
    if (!pending) return;
    pendingFocus.current = undefined;
    const element = attentionFocusElement(pending.target);
    if (element) {
      element.scrollIntoView({ block: "nearest" });
      element.focus({ preventScroll: true });
      // The plan opens over the focused decision only after it is found, so
      // the decision is where focus returns when the plan closes.
      if (pending.openPlan && pending.target.kind === "attempt") {
        setPlanRequest({ ...pending.target });
      }
      return;
    }
    setSelectedId(undefined);
    setAttentionFocus(undefined);
    setNavigationNotice(
      `${pending.title} could not be opened: its exact panel is no longer shown. The latest state was requested; nothing was executed.`,
    );
    void refresh();
  });
  useEffect(() => {
    const section = pendingSection.current;
    if (!section) return;
    pendingSection.current = undefined;
    const element = document.getElementById(section);
    element?.scrollIntoView({ block: "start" });
    element?.focus({ preventScroll: true });
  });
  useEffect(() => {
    if (appearance !== "system" || typeof window.matchMedia !== "function") {
      return;
    }
    const query = window.matchMedia("(prefers-color-scheme: dark)");
    const follow = () => applyAppearance("system");
    query.addEventListener("change", follow);
    return () => query.removeEventListener("change", follow);
  }, [appearance]);
  useEffect(() => {
    if (!state.incarnation) return;
    const waits = currentWaits(state);
    const announced = announcedWaits.current;
    if (announced?.incarnation !== state.incarnation) {
      // A first or reset snapshot lists current waits without replaying alerts.
      announcedWaits.current = {
        incarnation: state.incarnation,
        keys: new Set(waits.map((wait) => wait.key)),
      };
      return;
    }
    const fresh = waits.filter((wait) => !announced.keys.has(wait.key));
    for (const wait of fresh) announced.keys.add(wait.key);
    const api = notificationApi();
    if (!fresh.length || browserAlerts !== "on" || !api || pageFocused()) {
      return;
    }
    for (const wait of fresh) {
      try {
        const notification = new api(`LLMRelay: ${wait.title}`, {
          body:
            `${wait.detail}\nOpen LLMRelay to act; this notification does not approve or run anything.`,
          tag: `llmrelay:${state.incarnation}:${wait.key}`,
        });
        notification.onclick = () => {
          window.focus();
          notification.close();
          openWaitRef.current(wait);
        };
      } catch {
        setBrowserAlerts("failed");
        return;
      }
    }
  }, [state, browserAlerts]);
  useEffect(() => {
    const controller = new AbortController();
    if (state.incarnation) {
      void settleDraftDeletions(state, controller.signal).catch(() => {
        // Unreadable storage leaves existing operation identities available for replay.
      });
    }
    return () => controller.abort();
  }, [state]);
  useEffect(() => {
    savePreference("agenticjira.page", page);
  }, [page]);
  useEffect(() => {
    savePreference("agenticjira.project", project);
  }, [project]);
  useEffect(() => {
    savePreference("agenticjira.task", selectedId);
  }, [selectedId]);
  useEffect(() => {
    if (!state.generated_at) return;
    if (project && !state.projects.some((item) => item.id === project)) {
      setProject(undefined);
    }
    if (selectedId && !state.tasks.some((item) => item.id === selectedId)) {
      setSelectedId(undefined);
    }
  }, [state.generated_at, state.projects, state.tasks, project, selectedId]);
  const tasks = useMemo(
    () =>
      project
        ? state.tasks.filter((task) => task.project_id === project)
        : state.tasks,
    [state.tasks, project],
  );
  const selected = state.tasks.find((task) => task.id === selectedId);
  const cmuxSurfaces = useMemo(
    () =>
      Object.fromEntries(
        state.active_sessions
          .filter((session) => !!session.cmux_surface)
          .map((session) => [session.id, session.cmux_surface!] as const),
      ),
    [state.active_sessions],
  );
  const nav = (value: Page) => {
    setPage(value);
    setAttentionFocus(undefined);
    setSourceConversation(undefined);
    setMenuOpen(false);
    if (value === "recipes") {
      setSelectedId(undefined);
      setForm(undefined);
    }
  };
  // Approvals and attention are reachable from every page without scrolling.
  const openWorkspaceSection = (section: string) => {
    setPage("workspace");
    setMenuOpen(false);
    pendingSection.current = section;
    if (page === "workspace") {
      const element = document.getElementById(section);
      element?.scrollIntoView({ block: "start" });
      element?.focus({ preventScroll: true });
      pendingSection.current = undefined;
    }
  };
  const openSetup = (projectId: string) => {
    setMenuOpen(false);
    setProject(projectId);
    setPage("roles");
    setSelectedId(undefined);
    setForm(undefined);
  };
  // Opening a task directly ends any attention route, so the task shows its own
  // current records rather than a stale exact binding.
  const openTask = (task: Task, opener?: HTMLElement) => {
    taskOpener.current = opener ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    pendingFocus.current = undefined;
    setAttentionFocus(undefined);
    setPlanRequest(undefined);
    setNavigationNotice("");
    setSelectedId(task.id);
  };
  // Reconciles against the newest accepted snapshot, which can be ahead of
  // the rendered one. Navigation only opens and focuses; it never acts.
  const navigateAttention = (
    item: AttentionItem,
    target: AttentionTarget,
    intent?: AttentionIntent,
  ): string | undefined => {
    setNavigationNotice("");
    const latest = live.current?.latest() ?? state;
    const problem = attentionTargetProblem(latest, item, target);
    if (problem) {
      void refresh();
      return `${item.title} changed before it could open: ${problem} The latest state was requested; nothing was executed.`;
    }
    routeTo(
      latest,
      item.title,
      target,
      target.kind === "role_settings"
        ? "roles"
        : item.action?.kind === "open_agent_output"
        ? "activity"
        : "overview",
      intent === "open_plan" && item.action?.kind === "review_plan",
    );
    return undefined;
  };
  const routeTo = (
    latest: AppState,
    title: string,
    target: AttentionTarget,
    taskTab: TaskTab,
    openPlan = false,
  ) => {
    setPlanRequest(undefined);
    if (
      "project_id" in target &&
      latest.projects.some((candidate) => candidate.id === target.project_id)
    ) {
      setProject(target.project_id);
    }
    setForm(undefined);
    switch (target.kind) {
      case "conversation":
        setPage("conversations");
        setSourceConversation(undefined);
        setSelectedId(undefined);
        break;
      case "project_setup":
        setPage("roles");
        setSelectedId(undefined);
        break;
      case "permission_request":
        setPage("workspace");
        setSelectedId(undefined);
        break;
      case "diagnostics":
        setPage("diagnostics");
        setSelectedId(undefined);
        break;
      default:
        // A setup session has no task; its output is on the Workspace.
        if (!latest.tasks.some((task) => task.id === target.task_id)) {
          setPage("workspace");
          setSelectedId(undefined);
          break;
        }
        setTaskTabs((current) => ({ ...current, [target.task_id]: taskTab }));
        setSelectedId(target.task_id);
    }
    // A fresh object re-renders, and so re-focuses, a repeated click.
    setAttentionFocus({ ...target });
    pendingFocus.current = { title, target, openPlan };
  };
  useEffect(() => {
    const controller = live.current;
    const snapshot = controller?.latest();
    if (!hasAcceptedSnapshot || !controller || !snapshot) return;
    const activation = pendingDesktopActivation();
    if (!activation) return;
    if (activation === "stale") {
      clearDesktopActivation(activation);
      setNavigationNotice("This desktop attention episode changed or could not be identified. Choose an item from the current dashboard.");
      return;
    }
    const request = new AbortController();
    let cancelled = false;
    const stillCurrent = () => !cancelled && live.current === controller &&
      controller.latest()?.incarnation === snapshot.incarnation &&
      controller.latest()?.revision === snapshot.revision &&
      pendingDesktopActivation() === activation;
    void desktopTarget(activation, request.signal).then((result) => {
      if (!stillCurrent()) return;
      if (result.outcome === "stale") {
        clearDesktopActivation(activation);
        setNavigationNotice(result.message);
        return;
      }
      const latest = controller.latest();
      if (
        !latest || latest.incarnation !== result.incarnation ||
        latest.revision !== result.revision
      ) {
        setNavigationNotice("Attention changed while the desktop item was opening. Refresh the dashboard and select the current item.");
        return;
      }
      const item = latest.attention.find((entry) => entry.id === result.attention_id);
      if (!item) {
        clearDesktopActivation(activation);
        setNavigationNotice("That attention episode is no longer in the current dashboard. Refresh to inspect current items.");
        return;
      }
      clearDesktopActivation(activation);
      const problem = navigateAttention(item, result.target);
      if (problem) setNavigationNotice(problem);
    }).catch(() => {
      if (stillCurrent()) setNavigationNotice("Desktop attention could not be revalidated. Sign in or refresh to retry opening this item.");
    });
    // Same-revision watchdog reads do not retry a failed target read. A changed
    // accepted snapshot or an explicit successful refresh provides the next try.
    return () => {
      cancelled = true;
      request.abort();
    };
  }, [hasAcceptedSnapshot, state.incarnation, state.revision, desktopRetry]);
  // Rechecks the wait against the newest accepted snapshot; opening never acts.
  const openWait = (wait: WaitNotice) => {
    setNavigationNotice("");
    const latest = live.current?.latest() ?? state;
    const current = currentWaits(latest).find((item) => item.key === wait.key);
    if (!current) {
      void refresh();
      setNavigationNotice(
        `${wait.title}: this notice changed or was dismissed. The latest state was requested; nothing was executed.`,
      );
      return;
    }
    routeTo(latest, current.title, current.target, "activity");
  };
  openWaitRef.current = openWait;
  const openPermission = (request: PermissionRequest) =>
    openWait(permissionWait(state, request));
  const chooseAppearance = (next: Appearance) => {
    setAppearance(next);
    applyAppearance(next);
    try {
      localStorage.setItem(appearanceKey, next);
    } catch {
      // Unavailable storage keeps the choice for this page only.
    }
  };
  const enableBrowserAlerts = async () => {
    const api = notificationApi();
    if (!api) {
      setBrowserAlerts("unavailable");
      return;
    }
    try {
      setBrowserAlerts(browserAlertsFor(await api.requestPermission()));
    } catch {
      setBrowserAlerts("failed");
    }
  };
  // A card or header action opens the same exact item the inbox would.
  const openTaskAction = (action: TaskAction, itemId = action.item_id) => {
    const latest = live.current?.latest() ?? state;
    const item = action.item_ids.includes(itemId)
      ? latest.attention.find((candidate) => candidate.id === itemId)
      : undefined;
    if (!item?.target) {
      void refresh();
      setNavigationNotice(
        "That task's next step changed before it could open. The latest state was requested; nothing was executed.",
      );
      return;
    }
    const problem = navigateAttention(item, item.target);
    if (problem) setNavigationNotice(problem);
  };
  // Controls' failed-step row opens the exact attention item the inbox would;
  // a binding the newest snapshot no longer offers is refused, never replaced.
  const openRecoveryRecord = (
    taskId: string,
    attemptId: string,
    recoveryId: string,
  ): string | undefined => {
    const latest = live.current?.latest() ?? state;
    const item = latest.attention.find(({ target }) =>
      target?.kind === "recovery_record" && target.task_id === taskId &&
      target.attempt_id === attemptId && target.recovery_id === recoveryId
    );
    if (!item?.target) {
      void refresh();
      return "That failed step changed before it could open. The latest state was requested; nothing was executed.";
    }
    return navigateAttention(item, item.target);
  };
  const queue = async () => {
    const current = state.projects.find((v) => v.id === project);
    if (!current) return;
    try {
      await command({
        kind: "set_queue_paused",
        operation_id: operationId(),
        project_id: current.id,
        expected_version: current.version,
        paused: !current.queue_paused,
      });
      refresh();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  if (loading) {
    return (
      <main className="boot">
        <div className="logo">lr</div>
        <p>Connecting to LLMRelay on this computer…</p>
      </main>
    );
  }
  const projectTasks = project
    ? state.tasks.filter((task) => task.project_id === project)
    : state.tasks;
  const attentionCount = state.attention.filter((item) =>
    !item.target || !project || !("project_id" in item.target) ||
    item.target.project_id === project
  ).length;
  const approvalCount = pendingApprovalCount(state);
  const waits = currentWaits(state);
  const dialogOpen = !!selected || !!form;
  return (
    <div className={`app-shell${menuOpen ? " menu-open" : ""}`}>
      <aside className="sidebar" data-dashboard-background inert={dialogOpen}>
        <div className="brand">
          <span className="logo" aria-hidden="true">lr</span>
          <div>
            <strong>LLMRelay</strong>
            <small>Local workspace</small>
          </div>
          <button
            className="menu-toggle"
            aria-expanded={menuOpen}
            aria-controls="sidebar-menu"
            onClick={() => setMenuOpen((open) => !open)}
          >
            {menuOpen ? "Close menu" : "Menu"}
          </button>
        </div>
        <div className="sidebar-menu" id="sidebar-menu">
          <nav aria-label="Main navigation">
            {pages.map((item) => (
              <Fragment key={item.id}>
                {item.group && <span className="nav-section">{item.group}</span>}
                <button
                  className={page === item.id ? "active" : ""}
                  aria-current={page === item.id ? "page" : undefined}
                  onClick={() => nav(item.id)}
                >
                  <span className="nav-icon" aria-hidden="true">{item.icon}</span>
                  <span className="nav-label">{item.label}</span>
                  {item.id === "workspace" && attentionCount + approvalCount > 0 && (
                    <span className="nav-badge">
                      <span aria-hidden="true">{attentionCount + approvalCount}</span>
                      <span className="visually-hidden">
                        , {attentionCount + approvalCount} waiting for you
                      </span>
                    </span>
                  )}
                </button>
              </Fragment>
            ))}
          </nav>
          <ProjectPicker
            adding={addingProject}
            setAdding={setAddingProject}
            projects={state.projects}
            selected={project}
            onSelect={setProject}
            onChanged={refresh}
            onAdded={openSetup}
          />
          <div className="sidebar-preferences">
            <label>
              Appearance
              <select
                value={appearance}
                onChange={(event) => {
                  if (isAppearance(event.target.value)) {
                    chooseAppearance(event.target.value);
                  }
                }}
              >
                <option value="system">System</option>
                <option value="light">Light</option>
                <option value="dark">Dark</option>
              </select>
            </label>
            {browserAlerts === "off" && (
              <button type="button" onClick={() => void enableBrowserAlerts()}>
                Enable browser notifications
              </button>
            )}
            <small className="browser-alerts-hint">
              {browserAlertHints[browserAlerts]}
            </small>
          </div>
          <footer
            title={lastSuccessfulAt || state.generated_at
              ? `Last successful update: ${
                new Date(lastSuccessfulAt || state.generated_at).toLocaleString()
              }`
              : undefined}
          >
            <span
              aria-hidden="true"
              className={`status ${connection.online ? "observed" : "offline"}`}
            />
            {connection.online ? "Local service" : "Service offline"}
            <br />
            <small>
              {connection.online
                ? "Connected"
                : lastSuccessfulAt || state.generated_at
                ? "Showing last successful state"
                : "State unavailable"}
            </small>
            {!connection.online && (
              <button
                className="link-button"
                disabled={connection.refreshing}
                onClick={() => void refresh()}
              >
                {connection.refreshing ? "Reconnecting…" : "Retry connection"}
              </button>
            )}
          </footer>
        </div>
      </aside>
      <main className="content" data-dashboard-background inert={dialogOpen}>
        <header className="topbar">
          <div className="topbar-title">
            {state.projects.find((v) => v.id === project)?.display_name ||
              "All projects"}
            <small>
              {projectTasks.filter((t) =>
                !t.archived && !["done", "cancelled"].includes(t.lifecycle)
              ).length} active tasks
            </small>
          </div>
          <div className="waiting-links" aria-label="Waiting for you">
            <button
              className={attentionCount ? "waiting-link has-items" : "waiting-link"}
              onClick={() => openWorkspaceSection("workspace-attention")}
            >
              Needs your attention
              <span className="count">{attentionCount}</span>
            </button>
            <button
              className={approvalCount ? "waiting-link has-items" : "waiting-link"}
              onClick={() => openWorkspaceSection("workspace-approvals")}
            >
              Approvals<span className="count">{approvalCount}</span>
            </button>
          </div>
          <div className="button-row topbar-actions">
            <button onClick={queue} disabled={!project}>
              {state.projects.find((v) => v.id === project)?.queue_paused
                ? "Resume project queue"
                : "Pause project queue"}
            </button>
            <button
              className="primary"
              onClick={() => {
                setEditing(undefined);
                setPromotion(undefined);
                setForm("new");
              }}
            >
              ＋ New task
            </button>
          </div>
        </header>
        {(error || connection.error) && (
          <div className="global-error" role="alert">
            <ErrorNotice error={error || connection.error || ""} />
            <button
              disabled={connection.refreshing}
              onClick={() =>
                void refresh()}
            >
              {connection.refreshing ? "Reconciling…" : "Refresh and reconcile"}
            </button>
          </div>
        )}
        {waits.length > 0 && (
          <section className="wait-notices" aria-labelledby="wait-notices-title">
            <h2 id="wait-notices-title">Waiting for you now</h2>
            <ul aria-live="polite">
              {waits.map((wait) => (
                <li key={wait.key}>
                  <span className="wait-notice-copy">
                    <strong>{wait.title}</strong>
                    <small>{wait.detail}</small>
                  </span>
                  <button type="button" onClick={() => openWait(wait)}>
                    {wait.action}
                    <span className="visually-hidden">: {wait.title}</span>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        )}
        {navigationNotice && (
          <p className="attention-notice" role="status">
            {navigationNotice}
            <button
              type="button"
              onClick={() => setNavigationNotice("")}
            >
              Dismiss
            </button>
          </p>
        )}
        {page === "workspace" && (
          <Workspace
            onAddProject={() => {
              setMenuOpen(true);
              setAddingProject(true);
            }}
            state={state}
            onSelect={(task) => {
              setProject(task.project_id);
              openTask(task);
            }}
            onChanged={refresh}
            onOpenSetup={openSetup}
            onNavigateAttention={navigateAttention}
            onTaskAction={openTaskAction}
            onOpenPermission={openPermission}
            onViewCmuxSession={viewCmuxSession}
            onSetCmuxKeyboardControl={setCmuxSessionKeyboardControl}
            onDiscardCmuxSurface={discardCmuxSessionSurface}
          />
        )} {page === "board" && (
          <>
            <header className="page-heading">
              <div>
                <span className="eyebrow">Work</span>
                <h1>Tasks</h1>
                <p>
                  Open a task to see its next step. Select Completed to find finished work.
                </p>
              </div>
            </header>
            <TaskBoard
              tasks={tasks}
              projects={state.projects}
              sessions={state.active_sessions}
              taskActions={state.task_actions}
              permissionRequests={state.permission_requests}
              onTaskAction={openTaskAction}
              onOpenPermission={openPermission}
              onOpen={openTask}
              onEdit={(task) => {
                setEditing(task);
                setForm("edit");
              }}
              onChanged={refresh}
            />
          </>
        )}
        {page === "conversations" && (project
          ? <ConversationWorkspace
              key={`${state.incarnation}:${project}`}
              projectId={project}
              revision={state.revision}
              execution={state.workflow_execution?.find((item) => item.project_id === project)}
              onOpenSetup={openSetup}
              onOpenProviders={() => nav("providers")}
              target={attentionFocus?.kind === "conversation" && attentionFocus.project_id === project ? attentionFocus : undefined}
              targetCurrent={attentionFocus?.kind !== "conversation" || state.attention.some((item) => item.target?.kind === "conversation" && JSON.stringify(item.target) === JSON.stringify(attentionFocus))}
              onLeaveTarget={() => setAttentionFocus(undefined)}
              sourceConversationId={sourceConversation?.project_id === project ? sourceConversation.conversation_id : undefined}
              onPromote={(input) => { setPromotion(input); setEditing(undefined); setForm("new"); }}
            />
          : <section className="panel"><h1>Conversations</h1><p>Choose a project in the sidebar to start a conversation or read a saved one.</p></section>)}
        {page === "recipes" && (
          <Recipes
            key={project || "all"}
            state={state}
            project={state.projects.find((item) => item.id === project)}
            onChanged={refresh}
            onOpenTask={async (taskId) => {
              const sourceProject = project;
              await refresh();
              if (
                currentProject.current !== sourceProject ||
                currentPage.current !== "recipes"
              ) return;
              const task = live.current?.latest()?.tasks.find((item) =>
                item.id === taskId && item.project_id === sourceProject
              );
              if (task) {
                openTask(task);
              } else {
                setNavigationNotice(
                  "The draft was created, but its task detail is not in the latest state. Refresh and open it from the board.",
                );
              }
            }}
          />
        )}
        {page === "roles" && (
          <section>
            <header className="page-heading">
              <div>
                <span className="eyebrow">Projects and agents</span>
                <h1>Projects</h1>
                <p>
                  Choose a project to set up its agents and checks. Verify and apply your settings before an agent uses them.
                </p>
              </div>
            </header>
            <h2 className="settings-group-title">Project settings</h2>
            {state.projects.filter((item) => !project || item.id === project)
              .map((item) => {
                const setupResolution = resolveProjectSetup(
                  item,
                  state.trip_setups || [],
                );
                return (
                  <Fragment key={item.id}>
                    <ProjectSettings
                      project={item}
                      setup={setupResolution.setup}
                      tripChecks={(state.trip_checks || []).filter((check) =>
                        check.project_id === item.id &&
                        check.config_revision_id ===
                          item.trip?.active_config_revision_id
                      )}
                      cmuxSurfaces={cmuxSurfaces}
                      execution={state.workflow_execution?.find((execution) =>
                        execution.project_id === item.id
                      )}
                      tasks={state.tasks}
                      onChanged={refresh}
                      onViewSession={viewCmuxSession}
                    />
                    {setupResolution.warning && (
                      <ErrorNotice error={setupResolution.warning} />
                    )}
                  </Fragment>
                );
              })}
            {tasks.map((task) => (
              <RoleSettings
                key={task.id}
                task={task}
                project={state.projects.find((item) =>
                  item.id === task.project_id
                )}
                sessions={state.active_sessions}
                switches={state.switches}
                lanes={state.trip_lanes || []}
                productionRestrictions={state.production_role_restrictions}
                capabilities={state.capabilities}
                runtimeAdmissions={(state.trip_setups || []).filter((setup) =>
                  setup.project_id === task.project_id
                ).flatMap((setup) => setup.runtime_admissions)}
                actions={state.continuation_actions}
                execution={state.workflow_execution?.find((execution) =>
                  execution.project_id === task.project_id
                )}
                tasks={state.tasks}
                onChanged={refresh}
              />
            ))}
            {!tasks.length && (
              <p className="empty">
                Create a task to see and change its agent settings.
              </p>
            )}
            <section className="panel capabilities">
              <h3>Agent verification records</h3>
              {state.capabilities.map((item, index) => (
                <div key={index}>
                  <strong>
                    {providerLabel(item.provider)} ·{" "}
                    {stateLabel(String(item.role))}
                  </strong>
                  <span className={`badge ${item.status}`}>
                    {item.status === "supported"
                      ? "Verified"
                      : stateLabel(item.status)}
                  </span>
                  <small>
                    {stateLabel(item.mode)}
                    {item.version ? ` · ${item.version}` : ""} ·{" "}
                    {item.checked_at
                      ? `checked ${new Date(item.checked_at).toLocaleString()}`
                      : "never checked"}
                  </small>
                  {item.gaps.length > 0 && (
                    <small>Missing evidence: {item.gaps.join(" · ")}</small>
                  )}
                  <CompatibilityDetails
                    compatibility={item.compatibility}
                    verification={item.status === "supported" ? "saved_record" : undefined}
                  />
                </div>
              ))}
            </section>
          </section>
        )}
        {page === "providers" && (
          <section>
            <header className="page-heading">
              <div>
                <span className="eyebrow">App-wide</span>
                <h1>Providers</h1>
                <p>
                  Check which agent tools are installed and signed in on this computer. Open a task to review its permissions.
                </p>
              </div>
            </header>
            <ProviderSettings
              key={state.incarnation}
              validation={state.provider_validation}
              knownModels={knownProviderModels(state)}
              onChanged={() => void refresh()}
            />
          </section>
        )}
        {page === "knowledge" && (project ? <Knowledge key={`${state.incarnation}:${project}`} projectId={project} /> : <section className="panel"><h1>Project notes</h1><p>Choose a project in the sidebar to find its saved notes and sources.</p></section>)}
        {page === "history" && (
          <History
            tasks={state.tasks}
            projects={state.projects}
            projectId={project}
            incarnation={state.incarnation}
            onOpen={openTask}
            onChanged={refresh}
          />
        )} {page === "diagnostics" && (
          <div data-attention-target="diagnostics" tabIndex={-1}>
            <DiagnosticsPanel
              incarnation={state.incarnation}
              projects={state.projects}
              capabilities={state.capabilities}
              setups={state.trip_setups || []}
              attention={state.attention}
            />
          </div>
        )}
      </main>
      {selected && (
        <TaskDetail
          key={selected.id}
          task={selected}
          returnFocus={taskOpener}
          state={state}
          selectedRecoveryId={attentionFocus?.kind === "recovery_record" &&
              attentionFocus.task_id === selected.id
            ? attentionFocus.recovery_id
            : undefined}
          settingsFocus={attentionFocus?.kind === "role_settings" &&
              attentionFocus.task_id === selected.id
            ? attentionFocus
            : undefined}
          planRequest={planRequest?.task_id === selected.id ? planRequest : undefined}
          tab={taskTabs[selected.id] || "overview"}
          onTabChange={(tab) =>
            setTaskTabs((current) => ({ ...current, [selected.id]: tab }))}
          onClose={() => {
            taskOpener.current = null;
            setSelectedId(undefined);
            setAttentionFocus(undefined);
            setPlanRequest(undefined);
          }}
          onChanged={refresh}
          onOpenSetup={(projectId) => {
            setSelectedId(undefined);
            openSetup(projectId);
          }}
          onOpenConversation={(projectId, conversationId) => {
            setSelectedId(undefined); setAttentionFocus(undefined); setProject(projectId);
            setSourceConversation({ project_id: projectId, conversation_id: conversationId }); setPage("conversations");
          }}
          onTaskAction={openTaskAction}
          onOpenRecoveryRecord={(attemptId, recoveryId) =>
            openRecoveryRecord(selected.id, attemptId, recoveryId)}
          onOpenPermission={openPermission}
          onViewCmuxSession={viewCmuxSession}
          onSetCmuxKeyboardControl={setCmuxSessionKeyboardControl}
          onDiscardCmuxSurface={discardCmuxSessionSurface}
        />
      )} {form && (
        <TaskForm
          projects={state.projects}
          selectedProjectId={project}
          editing={editing}
          promotion={form === "new" ? promotion : undefined}
          onClose={() => { setForm(undefined); setPromotion(undefined); }}
          onSaved={(taskId, projectId) => {
            setForm(undefined);
            setPromotion(undefined);
            if (taskId) {
              const before = acceptedSnapshots.current;
              setCreatedTaskId({ id: taskId, project_id: projectId, after: before });
              void refresh().then(() => {
                if (acceptedSnapshots.current <= before) setNavigationNotice("The task was saved. Refresh the dashboard to load and open its exact returned task ID.");
              }).catch(() => setNavigationNotice("The task was saved, but refresh failed. Refresh the dashboard to open its exact returned task ID."));
            } else void refresh();
          }}
          onOpenSetup={openSetup}
          workflowExecution={state.workflow_execution}
        />
      )}
    </div>
  );
}
